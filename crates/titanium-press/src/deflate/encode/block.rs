//! Block assembly: the symbols of a block, their frequencies, the exact
//! size of each block type and the emission of the cheapest one (RFC 1951
//! section 3.2).
//!
//! A block keeps its matches as [`Seq`] entries that count the literals
//! before them, and its literals as bytes, unless they stay in the input
//! of the parser. The frequencies are counted when the block is emitted,
//! and the symbols are written from packed code tables ([`Packed`])
//! through a [`Sink`].

use super::codes::{
    DIST_CODES, DIST_EXTRA, END_OF_BLOCK, FIXED, FIXED_DIST_LENS, FIXED_LITLEN_LENS, LENGTH_EXTRA,
    LENGTH_SYMBOL, LITLEN_CODES, MAX_DIST_BITS, MAX_LENGTH_BITS, Packed, dist_symbol,
};
use super::huffman::{build_lengths, canonical_codes};
use super::ring::{Ring, View};
use super::writer::{BitWriter, Sink};

/// The most symbols a block holds before it is emitted.
pub(super) const BLOCK_SYMBOLS: usize = 16384;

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

/// The symbols of the current block: its matches with the number of
/// literals before each, and its literals. A parser either gives every
/// literal ([`Block::literal`], [`Block::matched`], [`Block::emit`]) or
/// leaves the literals in its input and counts them
/// ([`Block::count_literal`], [`Block::seq`], [`Block::emit_input`]).
#[derive(Clone)]
pub(super) struct Block {
    literals: Vec<u8>,
    seqs: Vec<Seq>,
    /// The number of literals after the last match.
    run: u32,
    /// The occurrences of each literal counted so far.
    literal_freq: [u32; 256],
}

impl core::fmt::Debug for Block {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Block")
            .field("literals", &self.literals.len())
            .field("matches", &self.seqs.len())
            .finish_non_exhaustive()
    }
}

/// The symbol frequencies of a block.
struct Freqs {
    litlen: [u32; LITLEN_CODES],
    dist: [u32; DIST_CODES],
}

impl Freqs {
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

/// Adds the number of occurrences of each byte of `literals` to `freq`.
fn count_literals(literals: &[u8], freq: &mut [u32; 256]) {
    if literals.len() < 2048 {
        for &byte in literals {
            freq[usize::from(byte)] += 1;
        }
        return;
    }
    // Four tables, so that equal neighbouring bytes do not wait for each
    // other's count.
    let mut counts = [[0u32; 256]; 4];
    let (quads, rest) = literals.as_chunks::<4>();
    for quad in quads {
        for (table, &byte) in counts.iter_mut().zip(quad) {
            table[usize::from(byte)] += 1;
        }
    }
    for &byte in rest {
        counts[0][usize::from(byte)] += 1;
    }
    for (i, total) in freq.iter_mut().enumerate() {
        *total += counts.iter().map(|table| table[i]).sum::<u32>();
    }
}

impl Block {
    /// A block that keeps its literals.
    pub(super) fn new() -> Self {
        Self {
            literals: Vec::with_capacity(BLOCK_SYMBOLS + LITERAL_PADDING),
            seqs: Vec::with_capacity(BLOCK_SYMBOLS),
            run: 0,
            literal_freq: [0; 256],
        }
    }

    /// A block of up to `matches` matches whose literals stay in the
    /// input.
    pub(super) fn with_matches(matches: usize) -> Self {
        Self {
            literals: Vec::new(),
            seqs: Vec::with_capacity(matches),
            run: 0,
            literal_freq: [0; 256],
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.literals.is_empty() && self.seqs.is_empty()
    }

    pub(super) fn is_full(&self) -> bool {
        self.literals.len() + self.seqs.len() >= BLOCK_SYMBOLS
    }

    /// The number of matches.
    #[inline(always)]
    pub(super) fn seq_count(&self) -> usize {
        self.seqs.len()
    }

    #[inline(always)]
    pub(super) fn literal(&mut self, byte: u8) {
        self.literals.push(byte);
        self.run += 1;
    }

    /// Records a match of `length` (3 to 258) at `distance` (1 to 32768).
    #[inline(always)]
    pub(super) fn matched(&mut self, length: usize, distance: usize) {
        self.seq(self.run as usize, length, distance);
        self.run = 0;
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
    /// (by exact bit count), then clears it. `raw` holds the input bytes
    /// the block covers when they are still available; without them a
    /// stored block is not considered. `last` sets BFINAL.
    pub(super) fn emit(
        &mut self,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        raw: Option<&[u8]>,
        last: bool,
    ) {
        count_literals(&self.literals, &mut self.literal_freq);
        let count = self.literals.len();
        self.literals.extend_from_slice(&[0; LITERAL_PADDING]);
        let literals = core::mem::take(&mut self.literals);
        self.emit_with(
            &literals[..],
            count,
            raw.map(|raw| (raw, &[][..])),
            w,
            out,
            last,
        );
        self.literals = literals;
        self.literals.clear();
        self.run = 0;
    }

    /// [`Block::emit`] for a block of [`Block::count_literal`] and
    /// [`Block::seq`], which covers the `len` bytes of input from the
    /// stream offset `start` in `ring`, with every literal counted.
    pub(super) fn emit_input(
        &mut self,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        ring: &Ring,
        start: usize,
        len: usize,
        last: bool,
    ) {
        let literals = (ring.view(), start);
        self.emit_with(literals, len, Some(ring.pieces(start, len)), w, out, last);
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

    /// Emits the block, whose literals `literals` gives: `count` of them,
    /// or for the literals of the input ([`Literals::INPUT`]) `count`
    /// bytes of input. `raw` is the input of the block, in two pieces,
    /// when it is still available.
    fn emit_with<L: Literals>(
        &mut self,
        literals: L,
        count: usize,
        raw: Option<(&[u8], &[u8])>,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        last: bool,
    ) {
        let freqs = self.count();
        let extra = freqs.extra_bits();
        let fixed_bits =
            freqs.code_bits(&FIXED_LITLEN_LENS[..LITLEN_CODES], &FIXED_DIST_LENS) + extra;
        let dynamic = Dynamic::new(&freqs);
        let dynamic_bits =
            freqs.code_bits(&dynamic.litlen_lens[..LITLEN_CODES], &dynamic.dist_lens) + extra;
        let stored_bits = raw.map(|(a, b)| stored_bits(a.len() + b.len(), w.bit_offset()));

        let use_fixed = fixed_bits <= dynamic.header_bits + dynamic_bits;
        let best = 3 + fixed_bits.min(dynamic.header_bits + dynamic_bits);
        match raw {
            Some((a, b)) if stored_bits.is_some_and(|bits| bits <= best) => {
                write_stored_pieces(w, out, a, b, last);
            }
            _ if use_fixed => {
                w.put(out, u64::from(last) | 1 << 1, 3);
                write_symbols(&self.seqs, literals, count, w, out, &FIXED, fixed_bits);
            }
            _ => {
                w.put(out, u64::from(last) | 2 << 1, 3);
                dynamic.write_header(w, out);
                let codes = Packed::new(&dynamic.litlen_lens, &dynamic.dist_lens);
                write_symbols(&self.seqs, literals, count, w, out, &codes, dynamic_bits);
            }
        }
        self.seqs.clear();
        self.literal_freq = [0; 256];
    }
}

/// Where the symbol writer finds the literals of a block, by position.
/// The positions start at 0.
pub(super) trait Literals: Copy {
    /// Whether the positions are those of the input, where the bytes of
    /// each match lie between the literals, and not those of the literals
    /// alone.
    const INPUT: bool;

    /// The three bytes from the position `at`; those past the last
    /// literal can be anything.
    fn triple(self, at: usize) -> [u8; 3];
}

/// The literals alone, with [`LITERAL_PADDING`] bytes after them.
impl Literals for &[u8] {
    const INPUT: bool = false;

    #[inline(always)]
    fn triple(self, at: usize) -> [u8; 3] {
        match self.get(at..at + 3) {
            Some(&[a, b, c]) => [a, b, c],
            _ => [0; 3],
        }
    }
}

/// The input in a ring, from a stream offset.
impl Literals for (View<'_>, usize) {
    const INPUT: bool = true;

    #[inline(always)]
    fn triple(self, at: usize) -> [u8; 3] {
        let span = self.0.span(self.1.wrapping_add(at) as u16);
        [span[0], span[1], span[2]]
    }
}

/// The bytes that follow the literals of a block, so that the writer can
/// read a whole triple at any literal.
const LITERAL_PADDING: usize = 3;

/// Writes the symbols of a block and its end of block, `bits` bits in
/// all, with the given codes. `literals` and `count` are as for
/// [`Block::emit_with`].
fn write_symbols<L: Literals>(
    seqs: &[Seq],
    literals: L,
    count: usize,
    w: &mut BitWriter,
    out: &mut Vec<u8>,
    codes: &Packed,
    bits: u64,
) {
    // Between two flushes: three literals, or a length and a distance.
    const _: () = assert!(3 * 15 <= Sink::ROOM);
    const _: () = assert!(MAX_LENGTH_BITS + MAX_DIST_BITS <= Sink::ROOM);
    let mut sink = w.begin(out, bits);
    let mut at = 0;
    for &seq in seqs {
        let run = seq.run as usize;
        write_literals(&mut sink, literals, at, run, codes);
        at += run;
        if L::INPUT {
            at += usize::from(seq.length_minus_3) + 3;
        }
        let (value, bits) = codes.length(seq.length_minus_3);
        sink.add(value, bits);
        let (value, bits) = codes.distance(seq.distance, seq.dist_symbol);
        sink.add(value, bits);
        sink.flush();
    }
    write_literals(&mut sink, literals, at, count.saturating_sub(at), codes);
    let (value, bits) = codes.end_of_block();
    sink.add(value, bits);
    let end = sink.finish();
    w.end(out, end);
}

/// Writes the `run` literals from the position `at` of `literals`, and
/// leaves fewer than 8 bits in the register of the sink.
#[inline(always)]
fn write_literals<L: Literals>(
    sink: &mut Sink<'_>,
    literals: L,
    mut at: usize,
    mut run: usize,
    codes: &Packed,
) {
    if run == 0 {
        return;
    }
    while run >= 3 {
        for byte in literals.triple(at) {
            let (value, bits) = codes.literal(byte);
            sink.add(value, bits);
        }
        sink.flush();
        at += 3;
        run -= 3;
    }
    if run != 0 {
        let [first, second, _] = literals.triple(at);
        let (value, bits) = codes.literal(first);
        sink.add(value, bits);
        if run == 2 {
            let (value, bits) = codes.literal(second);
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

    fn emit(block: &mut Block, raw: Option<&[u8]>) -> Vec<u8> {
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        block.emit(&mut w, &mut out, raw, true);
        w.align(&mut out);
        out
    }

    #[test]
    fn empty_block_is_fixed() {
        let mut block = Block::new();
        assert_eq!(emit(&mut block, Some(&[])), [0x03, 0x00]);
        assert!(block.is_empty());
    }

    #[test]
    fn single_literal_matches_zlib() {
        // zlib compresses "a" to the raw DEFLATE bytes 4b 04 00.
        let mut block = Block::new();
        block.literal(b'a');
        assert_eq!(emit(&mut block, Some(b"a")), [0x4b, 0x04, 0x00]);
    }

    #[test]
    fn incompressible_block_is_stored() {
        let raw: Vec<u8> = (0..=255u8).collect();
        let mut block = Block::new();
        for &b in &raw {
            block.literal(b);
        }
        let out = emit(&mut block, Some(&raw));
        assert_eq!(out[..5], [0x01, 0x00, 0x01, 0xff, 0xfe]);
        assert_eq!(out[5..], raw[..]);
        // Without the raw bytes the block cannot be stored.
        for &b in &raw {
            block.literal(b);
        }
        let out = emit(&mut block, None);
        assert_ne!(out[0] & 0x06, 0);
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
        let mut block = Block::new();
        for i in 0..2000usize {
            block.literal(b"etaoin shrdlu"[i % 13]);
            if i % 3 == 0 {
                block.matched(3 + i % 200, 1 + i * 13 % 30000);
            }
        }
        count_literals(&block.literals, &mut block.literal_freq);
        let dynamic = Dynamic::new(&block.count());
        assert!(dynamic.hlit >= 257 && dynamic.hlit <= 286);
        assert!(dynamic.hdist >= 1 && dynamic.hdist <= 30);
        assert!(dynamic.hclen >= 4 && dynamic.hclen <= 19);
        let out = emit(&mut block, None);
        assert_eq!(out[0] & 0x07, 0b101);
    }

    #[test]
    fn literal_only_block_has_two_distance_codes() {
        let mut block = Block::new();
        for i in 0..5000usize {
            block.literal((i * i % 7) as u8);
        }
        count_literals(&block.literals, &mut block.literal_freq);
        let dynamic = Dynamic::new(&block.count());
        assert_eq!(dynamic.hdist, 2);
        assert_eq!(dynamic.dist_lens[..2], [1, 1]);
    }
}
