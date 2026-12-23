//! Block assembly: the matches of a block, its symbol frequencies, the
//! exact size of each block type and the emission of the cheapest one
//! (RFC 1951 section 3.2).
//!
//! A block keeps its matches as [`Seq`] entries that count the literals
//! before them; the literals stay in the input, in the window. The
//! parsers count the literals, the rest is counted when the block is
//! emitted, and the symbols are written from packed code tables
//! ([`Packed`]) through a [`Sink`].

use alloc::vec::Vec;

use super::codes::{
    DIST_CODES, DIST_EXTRA, END_OF_BLOCK, FIXED, FIXED_DIST_LENS, FIXED_LITLEN_LENS, LENGTH_EXTRA,
    LENGTH_SYMBOL, LITLEN_CODES, MAX_DIST_BITS, MAX_LENGTH_BITS, Packed, dist_symbol,
};
use super::huffman::{build_lengths, canonical_codes};
use super::ring::{Ring, View};
use super::writer::{BitWriter, Sink};

/// The most bytes of one stored block.
pub(super) const MAX_STORED: usize = 65535;

/// The order of the code length code lengths in a dynamic header.
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// The extra bits of the code length symbols 16, 17 and 18.
const fn code_length_extra(symbol: u8) -> u32 {
    match symbol {
        16 => 2,
        17 => 3,
        18 => 7,
        _ => 0,
    }
}

/// A match and the literals before it.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(test, derive(PartialEq))]
struct Seq {
    /// The number of literals between the previous match and this one.
    run: u32,
    /// The match distance, 1 to 32768.
    distance: u16,
    /// The match length minus 3.
    length_minus_3: u8,
    /// The distance symbol, set when the block is counted.
    dist_symbol: u8,
}

/// The current block: its matches with the number of literals before
/// each, and the counts of its literals, which stay in the input.
#[derive(Clone)]
#[cfg_attr(test, derive(PartialEq))]
pub(super) struct Block {
    seqs: Vec<Seq>,
    /// The occurrences of each literal counted so far.
    literal_freq: [u32; 256],
}

impl core::fmt::Debug for Block {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Block")
            .field("matches", &self.seqs.len())
            .finish_non_exhaustive()
    }
}

/// The symbol frequencies of a block.
struct Freqs {
    litlen: [u32; LITLEN_CODES],
    dist: [u32; DIST_CODES],
}

/// The bits, in sixteenths, of a match of 3 to 8 bytes in a block: its
/// length symbol and a distance.
pub(super) type MatchCosts = [u32; 6];

/// Fewer matches than this say too little about their cost.
const MATCH_SAMPLE: u64 = 16;

impl Freqs {
    /// What a match of 3 to 8 bytes costs under the given code lengths:
    /// the code of its length, or of the average length where the block
    /// has no match that long, and the average code and extra bits of a
    /// distance. `None` where the matches are too few to tell.
    fn match_costs(&self, litlen: &[u8], dist: &[u8]) -> Option<MatchCosts> {
        let matches: u64 = self.dist.iter().map(|&f| u64::from(f)).sum();
        if matches < MATCH_SAMPLE {
            return None;
        }
        let distances: u64 = (self.dist.iter().zip(dist).zip(DIST_EXTRA))
            .map(|((&f, &len), extra)| u64::from(f) * u64::from(len + extra))
            .sum();
        let lengths: u64 = (self.litlen.iter().zip(litlen).skip(257))
            .map(|(&f, &len)| u64::from(f) * u64::from(len))
            .sum();
        let mut costs = [0; 6];
        for (cost, &len) in costs.iter_mut().zip(litlen.iter().skip(257)) {
            let length = match len {
                0 => lengths,
                len => u64::from(len) * matches,
            };
            *cost = (16 * (length + distances) / matches) as u32;
        }
        Some(costs)
    }

    /// The bits of the extra fields of the lengths and distances.
    fn extra_bits(&self) -> u64 {
        let lengths = self.litlen[257..]
            .iter()
            .zip(LENGTH_EXTRA)
            .map(|(&f, e)| u64::from(f) * u64::from(e));
        let distances = self
            .dist
            .iter()
            .zip(DIST_EXTRA)
            .map(|(&f, e)| u64::from(f) * u64::from(e));
        lengths.sum::<u64>() + distances.sum::<u64>()
    }

    /// The bits of the symbols' codes under the given code lengths.
    fn code_bits(&self, litlen: &[u8], dist: &[u8]) -> u64 {
        let l = self.litlen.iter().zip(litlen);
        let d = self.dist.iter().zip(dist);
        l.chain(d)
            .map(|(&f, &len)| u64::from(f) * u64::from(len))
            .sum()
    }
}

impl Block {
    /// A block of up to `matches` matches.
    pub(super) fn with_matches(matches: usize) -> Self {
        Self {
            seqs: Vec::with_capacity(matches),
            literal_freq: [0; 256],
        }
    }

    /// Reserve space before parsing the first input of an empty block.
    pub(super) fn reserve_matches(&mut self, count: usize) {
        self.seqs.reserve_exact(count);
    }

    /// The number of matches.
    #[inline(always)]
    pub(super) fn seq_count(&self) -> usize {
        self.seqs.len()
    }

    /// The counts of [`Block::count_literal`].
    #[inline(always)]
    pub(super) fn literal_counts(&mut self) -> &mut [u32; 256] {
        &mut self.literal_freq
    }

    /// Counts a literal that stays in the input.
    #[inline(always)]
    pub(super) fn count_literal(&mut self, byte: u8) {
        self.literal_freq[usize::from(byte)] += 1;
    }

    /// Records a match of `length` (3 to 258) at `distance` (1 to 32768)
    /// that follows `run` literals.
    #[inline(always)]
    pub(super) fn seq(&mut self, run: usize, length: usize, distance: usize) {
        debug_assert!((3..=258).contains(&length));
        debug_assert!((1..=32768).contains(&distance));
        self.seqs.push(Seq {
            run: run as u32,
            distance: distance as u16,
            length_minus_3: (length - 3) as u8,
            dist_symbol: 0,
        });
    }

    /// Emits the block as the smallest of a stored, fixed or dynamic block
    /// (by exact bit count), then clears it. The block covers the `len`
    /// bytes of input from the stream offset `start` in `ring`, and
    /// every literal among them is counted. `last` sets BFINAL. Returns
    /// what its short matches cost under its dynamic codes if there
    /// is another block to predict.
    pub(super) fn emit(
        &mut self,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        ring: &Ring,
        start: usize,
        len: usize,
        last: bool,
    ) -> Option<MatchCosts> {
        let freqs = self.count();
        let extra = freqs.extra_bits();
        let fixed_bits =
            freqs.code_bits(&FIXED_LITLEN_LENS[..LITLEN_CODES], &FIXED_DIST_LENS) + extra;
        let dynamic = Dynamic::new(&freqs);
        let dynamic_bits =
            freqs.code_bits(&dynamic.litlen_lens[..LITLEN_CODES], &dynamic.dist_lens) + extra;
        let coded_bits = fixed_bits.min(dynamic.header_bits + dynamic_bits);
        let view = ring.view();
        if stored_bits(len, w.bit_offset()) <= 3 + coded_bits {
            let (a, b) = ring.pieces(start, len);
            write_stored_pieces(w, out, a, b, last);
        } else if fixed_bits == coded_bits {
            w.put(out, u64::from(last) | 1 << 1, 3);
            write_symbols(&self.seqs, view, start, len, w, out, &FIXED, fixed_bits);
        } else {
            w.put(out, u64::from(last) | 2 << 1, 3);
            dynamic.write_header(w, out);
            let codes = Packed::new(&dynamic.litlen_lens, &dynamic.dist_lens);
            write_symbols(&self.seqs, view, start, len, w, out, &codes, dynamic_bits);
        }
        self.seqs.clear();
        self.literal_freq = [0; 256];
        if last {
            None
        } else {
            freqs.match_costs(&dynamic.litlen_lens[..LITLEN_CODES], &dynamic.dist_lens)
        }
    }

    /// Clears the block without writing it, and returns the same costs.
    pub(super) fn discard(&mut self) -> Option<MatchCosts> {
        let freqs = self.count();
        let dynamic = Dynamic::new(&freqs);
        self.clear();
        freqs.match_costs(&dynamic.litlen_lens[..LITLEN_CODES], &dynamic.dist_lens)
    }

    /// Clears the block without writing it.
    pub(super) fn clear(&mut self) {
        self.seqs.clear();
        self.literal_freq = [0; 256];
    }

    /// Counts the symbols of the block, with its end of block, and notes
    /// the distance symbol of each match.
    fn count(&mut self) -> Freqs {
        let mut freqs = Freqs {
            litlen: [0; LITLEN_CODES],
            dist: [0; DIST_CODES],
        };
        freqs.litlen[..256].copy_from_slice(&self.literal_freq);
        freqs.litlen[END_OF_BLOCK] = 1;
        for seq in &mut self.seqs {
            let length = usize::from(LENGTH_SYMBOL[usize::from(seq.length_minus_3)]);
            freqs.litlen[257 + length] += 1;
            let d = usize::from(seq.distance).wrapping_sub(1) & 0x7fff;
            let symbol = dist_symbol(d);
            seq.dist_symbol = symbol as u8;
            if let Some(freq) = freqs.dist.get_mut(symbol) {
                *freq += 1;
            }
        }
        freqs
    }
}

/// Writes the symbols of a block and its end of block, `bits` bits in
/// all, with the given codes. The block covers the `len` bytes of input
/// from the stream offset `start` in `ring`.
#[allow(
    clippy::too_many_arguments,
    reason = "the state of the hot loop, in registers"
)]
fn write_symbols(
    seqs: &[Seq],
    ring: View<'_>,
    start: usize,
    len: usize,
    w: &mut BitWriter,
    out: &mut Vec<u8>,
    codes: &Packed,
    bits: u64,
) {
    // Between two flushes: three literals, or a length and a distance.
    const _: () = assert!(3 * 15 <= Sink::ROOM);
    const _: () = assert!(MAX_LENGTH_BITS + MAX_DIST_BITS <= Sink::ROOM);
    let mut sink = w.begin(out, bits);
    let end = start + len;
    let mut at = start;
    for &seq in seqs {
        let run = seq.run as usize;
        write_literals(&mut sink, ring, at, run, codes);
        at += run + usize::from(seq.length_minus_3) + 3;
        let (value, bits) = codes.length(seq.length_minus_3);
        sink.add(value, bits);
        let (value, bits) = codes.distance(seq.distance, seq.dist_symbol);
        sink.add(value, bits);
        sink.flush();
    }
    write_literals(&mut sink, ring, at, end.saturating_sub(at), codes);
    let (value, bits) = codes.end_of_block();
    sink.add(value, bits);
    let end = sink.finish();
    w.end(out, end);
}

/// Writes the `run` literals from the stream offset `at` in `ring`, and
/// leaves fewer than 8 bits in the register of the sink.
#[inline(always)]
fn write_literals(
    sink: &mut Sink<'_>,
    ring: View<'_>,
    mut at: usize,
    mut run: usize,
    codes: &Packed,
) {
    if run == 0 {
        return;
    }
    while run >= 3 {
        for &byte in &ring.span(at as u16)[..3] {
            let (value, bits) = codes.literal(byte);
            sink.add(value, bits);
        }
        sink.flush();
        at += 3;
        run -= 3;
    }
    if run != 0 {
        let span = ring.span(at as u16);
        let (value, bits) = codes.literal(span[0]);
        sink.add(value, bits);
        if run == 2 {
            let (value, bits) = codes.literal(span[1]);
            sink.add(value, bits);
        }
        sink.flush();
    }
}

/// The bits of `len` bytes as stored blocks of at most [`MAX_STORED`]
/// bytes, starting `offset` bits into a byte.
fn stored_bits(len: usize, offset: u32) -> u64 {
    let blocks = len.div_ceil(MAX_STORED).max(1) as u64;
    let first_padding = u64::from((8 - (offset + 3) % 8) % 8);
    // Each block: 3 header bits, padding, LEN and NLEN; later blocks
    // start byte-aligned and pad by 5 bits.
    3 + first_padding + 32 + (blocks - 1) * 40 + 8 * len as u64
}

/// Writes `data` as stored blocks of at most [`MAX_STORED`] bytes (one
/// empty block for empty `data`); `last` sets BFINAL on the last one.
pub(super) fn write_stored(w: &mut BitWriter, out: &mut Vec<u8>, data: &[u8], last: bool) {
    let mut chunks = data.chunks(MAX_STORED).peekable();
    if chunks.peek().is_none() {
        write_stored_block(w, out, &[], &[], last);
    }
    while let Some(chunk) = chunks.next() {
        let is_last = last && chunks.peek().is_none();
        write_stored_block(w, out, chunk, &[], is_last);
    }
}

/// [`write_stored`] for data in two pieces. Pieces of more than
/// [`MAX_STORED`] bytes together are split between them as well.
fn write_stored_pieces(w: &mut BitWriter, out: &mut Vec<u8>, a: &[u8], b: &[u8], last: bool) {
    if b.is_empty() {
        write_stored(w, out, a, last);
    } else if a.len() + b.len() <= MAX_STORED {
        write_stored_block(w, out, a, b, last);
    } else {
        write_stored(w, out, a, false);
        write_stored(w, out, b, last);
    }
}

/// Writes one stored block of `a` followed by `b`.
fn write_stored_block(w: &mut BitWriter, out: &mut Vec<u8>, a: &[u8], b: &[u8], last: bool) {
    debug_assert!(a.len() + b.len() <= MAX_STORED);
    w.put(out, u64::from(last), 3);
    w.align(out);
    let len = (a.len() + b.len()) as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(a);
    out.extend_from_slice(b);
}

/// A dynamic Huffman block header: the code lengths and their run-length
/// encoding with the code length code.
struct Dynamic {
    litlen_lens: [u8; 288],
    dist_lens: [u8; 30],
    hlit: usize,
    hdist: usize,
    hclen: usize,
    /// Run-length encoded code lengths: (symbol 0-18, extra bits value).
    runs: [(u8, u8); LITLEN_CODES + DIST_CODES],
    run_count: usize,
    cl_lens: [u8; 19],
    cl_codes: [u16; 19],
    /// The header bits after the 3-bit block header.
    header_bits: u64,
}

impl Dynamic {
    fn new(freqs: &Freqs) -> Self {
        let mut litlen_lens = [0u8; 288];
        build_lengths(&freqs.litlen, 15, &mut litlen_lens[..LITLEN_CODES]);
        let mut dist_lens = [0u8; 30];
        build_lengths(&freqs.dist, 15, &mut dist_lens);
        let hlit = 257 + last_nonzero(&litlen_lens[257..LITLEN_CODES]);
        let hdist = 1usize.max(last_nonzero(&dist_lens));

        let mut lens = [0u8; LITLEN_CODES + DIST_CODES];
        lens[..hlit].copy_from_slice(&litlen_lens[..hlit]);
        lens[hlit..hlit + hdist].copy_from_slice(&dist_lens[..hdist]);
        let mut runs = [(0u8, 0u8); LITLEN_CODES + DIST_CODES];
        let run_count = run_length_encode(&lens[..hlit + hdist], &mut runs);
        let runs_used = &runs[..run_count];

        let mut cl_freq = [0u32; 19];
        for &(symbol, _) in runs_used {
            cl_freq[usize::from(symbol)] += 1;
        }
        let mut cl_lens = [0u8; 19];
        build_lengths(&cl_freq, 7, &mut cl_lens);
        let cl_codes = canonical_codes(&cl_lens);
        let hclen = 4usize.max(
            CODE_LENGTH_ORDER
                .iter()
                .rposition(|&s| cl_lens[s] != 0)
                .map_or(0, |i| i + 1),
        );
        let run_bits: u64 = runs_used
            .iter()
            .map(|&(symbol, _)| {
                u64::from(cl_lens[usize::from(symbol)]) + u64::from(code_length_extra(symbol))
            })
            .sum();
        let header_bits = 5 + 5 + 4 + 3 * hclen as u64 + run_bits;
        Self {
            litlen_lens,
            dist_lens,
            hlit,
            hdist,
            hclen,
            runs,
            run_count,
            cl_lens,
            cl_codes,
            header_bits,
        }
    }

    fn write_header(&self, w: &mut BitWriter, out: &mut Vec<u8>) {
        w.put(out, (self.hlit - 257) as u64, 5);
        w.put(out, (self.hdist - 1) as u64, 5);
        w.put(out, (self.hclen - 4) as u64, 4);
        for &symbol in &CODE_LENGTH_ORDER[..self.hclen] {
            w.put(out, u64::from(self.cl_lens[symbol]), 3);
        }
        for &(symbol, extra) in &self.runs[..self.run_count] {
            let s = usize::from(symbol);
            let bits = u32::from(self.cl_lens[s]);
            let value = u64::from(self.cl_codes[s]) | u64::from(extra) << bits;
            w.put(out, value, bits + code_length_extra(symbol));
        }
    }
}

/// The number of entries up to the last nonzero one.
fn last_nonzero(lens: &[u8]) -> usize {
    lens.iter().rposition(|&l| l != 0).map_or(0, |i| i + 1)
}

/// Run-length encodes code lengths with the symbols 16 (repeat the
/// previous length 3-6 times), 17 (3-10 zeros) and 18 (11-138 zeros)
/// into `runs` as (symbol, extra value) pairs; returns the pair count.
/// The literal/length and distance lengths form one sequence (RFC 1951
/// section 3.2.7), so runs may cross between them.
fn run_length_encode(lens: &[u8], runs: &mut [(u8, u8)]) -> usize {
    let mut count = 0;
    let mut push = |symbol: u8, extra: usize| {
        if let Some(slot) = runs.get_mut(count) {
            *slot = (symbol, extra as u8);
            count += 1;
        }
    };
    let mut i = 0;
    while i < lens.len() {
        let len = lens[i];
        let run = lens[i..].iter().take_while(|&&l| l == len).count();
        i += run;
        let mut left = run;
        if len == 0 {
            while left >= 11 {
                let n = left.min(138);
                push(18, n - 11);
                left -= n;
            }
            if left >= 3 {
                push(17, left - 3);
                left = 0;
            }
        } else {
            push(len, 0);
            left -= 1;
            while left >= 3 {
                let n = left.min(6);
                push(16, n - 3);
                left -= n;
            }
        }
        for _ in 0..left {
            push(len, 0);
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rle(lens: &[u8]) -> Vec<(u8, u8)> {
        let mut runs = vec![(0, 0); lens.len()];
        let n = run_length_encode(lens, &mut runs);
        runs.truncate(n);
        runs
    }

    /// Expands run-length encoded code lengths again.
    fn unrle(runs: &[(u8, u8)]) -> Vec<u8> {
        let mut lens = Vec::new();
        for &(symbol, extra) in runs {
            let extra = usize::from(extra);
            match symbol {
                16 => {
                    let prev = *lens.last().unwrap();
                    lens.extend(std::iter::repeat_n(prev, 3 + extra));
                }
                17 => lens.extend(std::iter::repeat_n(0, 3 + extra)),
                18 => lens.extend(std::iter::repeat_n(0, 11 + extra)),
                _ => lens.push(symbol),
            }
        }
        lens
    }

    #[test]
    fn run_length_encoding() {
        assert_eq!(rle(&[0; 2]), [(0, 0), (0, 0)]);
        assert_eq!(rle(&[0; 3]), [(17, 0)]);
        assert_eq!(rle(&[0; 10]), [(17, 7)]);
        assert_eq!(rle(&[0; 11]), [(18, 0)]);
        assert_eq!(rle(&[0; 138]), [(18, 127)]);
        assert_eq!(rle(&[0; 139]), [(18, 127), (0, 0)]);
        assert_eq!(rle(&[0; 141]), [(18, 127), (17, 0)]);
        assert_eq!(rle(&[0; 149]), [(18, 127), (18, 0)]);
        assert_eq!(rle(&[5; 3]), [(5, 0), (5, 0), (5, 0)]);
        assert_eq!(rle(&[5; 4]), [(5, 0), (16, 0)]);
        assert_eq!(rle(&[5; 7]), [(5, 0), (16, 3)]);
        assert_eq!(rle(&[5; 9]), [(5, 0), (16, 3), (5, 0), (5, 0)]);
        assert_eq!(rle(&[5; 10]), [(5, 0), (16, 3), (16, 0)]);
        assert_eq!(rle(&[1, 2, 0, 0, 0, 3]), [(1, 0), (2, 0), (17, 0), (3, 0)]);
    }

    #[test]
    fn run_length_round_trip() {
        let mut state = 7u32;
        for _ in 0..300 {
            let mut lens = Vec::new();
            while lens.len() < 316 {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let value = ((state >> 16) % 4) as u8 * ((state >> 20) % 3) as u8;
                let run = 1 + (state >> 24) as usize % 40;
                lens.extend(std::iter::repeat_n(value, run));
            }
            lens.truncate(316);
            let runs = rle(&lens);
            assert_eq!(unrle(&runs), lens);
            for &(symbol, extra) in &runs {
                match symbol {
                    16 => assert!(extra <= 3),
                    17 => assert!(extra <= 7),
                    18 => assert!(extra <= 127),
                    _ => assert!(symbol <= 15 && extra == 0),
                }
            }
        }
    }

    /// A block over the bytes of `input` from `start` on, with the
    /// matches `seqs`: the literals before each, its length and its
    /// distance.
    fn block(input: &[u8], start: usize, seqs: &[(usize, usize, usize)]) -> Block {
        let mut block = Block::with_matches(seqs.len());
        let mut at = start;
        for &(run, length, distance) in seqs {
            for &byte in &input[at..at + run] {
                block.count_literal(byte);
            }
            block.seq(run, length, distance);
            at += run + length;
        }
        for &byte in &input[at..] {
            block.count_literal(byte);
        }
        block
    }

    /// Emits that block as the final one of a stream.
    fn emit(input: &[u8], start: usize, seqs: &[(usize, usize, usize)]) -> Vec<u8> {
        let mut ring = Ring::new();
        for (i, piece) in input.chunks(40_000).enumerate() {
            ring.write(i * 40_000, piece);
        }
        let mut block = block(input, start, seqs);
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        block.emit(&mut w, &mut out, &ring, start, input.len() - start, true);
        w.align(&mut out);
        assert_eq!(block.seq_count(), 0);
        assert_eq!(block.literal_freq, [0; 256]);
        out
    }

    fn inflate(stream: &[u8]) -> Vec<u8> {
        let options = crate::deflate::InflateOptions::default();
        crate::deflate::inflate(stream, &options).unwrap_or_default()
    }

    #[test]
    fn short_matches_cost_their_length_code_and_a_distance() {
        let mut freqs = Freqs {
            litlen: [0; LITLEN_CODES],
            dist: [0; DIST_CODES],
        };
        let mut litlen = [0; LITLEN_CODES];
        let mut dist = [0; DIST_CODES];
        // 10 matches of 3 bytes with a 2-bit code, 30 of 5 bytes with a
        // 6-bit code: a length takes 5 bits on average.
        (freqs.litlen[257], litlen[257]) = (10, 2);
        (freqs.litlen[259], litlen[259]) = (30, 6);
        // 15 distances of 4 bits (symbol 0), too few to tell.
        (freqs.dist[0], dist[0]) = (15, 4);
        assert_eq!(freqs.match_costs(&litlen, &dist), None);
        // And 25 of 7 bits with 9 extra bits (symbol 20): 11.5 bits on
        // average.
        (freqs.dist[20], dist[20]) = (25, 7);
        let bits = |length: u32| 16 * length + 16 * 23 / 2;
        let other = bits(5);
        let expected = [bits(2), other, bits(6), other, other, other];
        assert_eq!(freqs.match_costs(&litlen, &dist), Some(expected));
        // The length of 9 bytes has a code, but is not a short match.
        (freqs.litlen[263], litlen[263]) = (0, 1);
        assert_eq!(freqs.match_costs(&litlen, &dist), Some(expected));
    }

    #[test]
    fn empty_block_is_fixed() {
        assert_eq!(emit(&[], 0, &[]), [0x03, 0x00]);
    }

    #[test]
    fn single_literal_matches_zlib() {
        // zlib compresses "a" to the raw DEFLATE bytes 4b 04 00.
        assert_eq!(emit(b"a", 0, &[]), [0x4b, 0x04, 0x00]);
    }

    #[test]
    fn incompressible_block_is_stored() {
        let raw: Vec<u8> = (0..=255u8).collect();
        let out = emit(&raw, 0, &[]);
        assert_eq!(out[..5], [0x01, 0x00, 0x01, 0xff, 0xfe]);
        assert_eq!(out[5..], raw[..]);
    }

    #[test]
    fn literals_come_from_the_input_between_the_matches() {
        let out = emit(b"abcabcabcd", 0, &[(3, 6, 3)]);
        assert_eq!(out[0] & 0x07, 0b011);
        assert_eq!(inflate(&out), b"abcabcabcd");
        // Runs of 0 to 7 literals, also after the last match, in a
        // small and in a larger dynamic block.
        for repeats in [1, 40] {
            let mut input = b"0123456789".to_vec();
            let mut seqs = Vec::new();
            for round in 0..repeats {
                for run in 0..8usize {
                    let text = format!("{:x<run$}", round % 10);
                    input.extend_from_slice(&text.as_bytes()[..run]);
                    let at = input.len();
                    input.extend_from_within(at - 9..at - 9 + 5);
                    seqs.push((run + if seqs.is_empty() { 10 } else { 0 }, 5, 9));
                }
            }
            for tail in 0..4 {
                let mut input = input.clone();
                input.extend_from_slice(&b"end"[..tail]);
                let out = emit(&input, 0, &seqs);
                assert_eq!(out[0] & 0x07, 0b101);
                assert_eq!(inflate(&out), input, "{repeats} {tail}");
            }
        }
    }

    #[test]
    fn block_wraps_around_the_ring() {
        // The block starts before the end of the ring and ends after it.
        let input: Vec<u8> = (0..66_000usize)
            .map(|i| b"etaoin shrdlu"[i * i % 13])
            .collect();
        for start in [65_000, 65_533, 65_534, 65_535] {
            let out = emit(&input, start, &[]);
            assert_eq!(inflate(&out), input[start..], "{start}");
        }
        let raw: Vec<u8> = (0..66_000usize)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect();
        let out = emit(&raw, 65_000, &[]);
        assert_eq!(out[..5], [0x01, 0xe8, 0x03, 0x17, 0xfc]);
        assert_eq!(out[5..], raw[65_000..]);
    }

    #[test]
    fn stored_blocks_split_at_65535_bytes() {
        for len in [0usize, 1, 65535, 65536, 131_070, 131_071] {
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let mut out = Vec::new();
            let mut w = BitWriter::new();
            write_stored(&mut w, &mut out, &data, true);
            w.align(&mut out);
            let blocks = len.div_ceil(MAX_STORED).max(1);
            assert_eq!(out.len(), len + 5 * blocks);
            assert_eq!(stored_bits(len, 0).div_ceil(8) as usize, out.len());
            let mut at = 0;
            let mut payload = Vec::new();
            for i in 0..blocks {
                assert_eq!(out[at], u8::from(i + 1 == blocks));
                let n = usize::from(u16::from_le_bytes([out[at + 1], out[at + 2]]));
                let nn = u16::from_le_bytes([out[at + 3], out[at + 4]]);
                assert_eq!(!nn as usize, n);
                assert!(n <= MAX_STORED);
                payload.extend_from_slice(&out[at + 5..at + 5 + n]);
                at += 5 + n;
            }
            assert_eq!(at, out.len());
            assert_eq!(payload, data);
        }
    }

    #[test]
    fn dynamic_header_is_complete() {
        // A block with literals and matches whose dynamic header is used.
        let mut block = Block::with_matches(2000);
        for i in 0..2000usize {
            block.count_literal(b"etaoin shrdlu"[i % 13]);
            if i % 3 == 0 {
                block.seq(1, 3 + i % 200, 1 + i * 13 % 30000);
            }
        }
        let dynamic = Dynamic::new(&block.count());
        assert!(dynamic.hlit >= 257 && dynamic.hlit <= 286);
        assert!(dynamic.hdist >= 1 && dynamic.hdist <= 30);
        assert!(dynamic.hclen >= 4 && dynamic.hclen <= 19);
    }

    #[test]
    fn literal_only_block_has_two_distance_codes() {
        let mut block = Block::with_matches(0);
        for i in 0..5000usize {
            block.count_literal((i * i % 7) as u8);
        }
        let dynamic = Dynamic::new(&block.count());
        assert_eq!(dynamic.hdist, 2);
        assert_eq!(dynamic.dist_lens[..2], [1, 1]);
    }
}
