//! Block assembly: the symbols of a block, their frequencies, the exact
//! size of each block type and the emission of the cheapest one (RFC 1951
//! section 3.2).

use super::huffman::{build_lengths, canonical_codes};
use super::writer::BitWriter;

/// The most symbols a block holds before it is emitted.
pub(super) const BLOCK_SYMBOLS: usize = 16384;

/// The most bytes of one stored block.
pub(super) const MAX_STORED: usize = 65535;

/// Literal/length symbols in use: 0-255 literals, 256 end of block,
/// 257-285 lengths.
const LITLEN_CODES: usize = 286;
/// Distance symbols in use.
const DIST_CODES: usize = 30;
/// The end-of-block symbol.
const END_OF_BLOCK: usize = 256;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The length symbol (0-28, for codes 257-285) of each length minus 3.
static LENGTH_SYMBOL: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut code = 0;
    while code < 28 {
        let base = LENGTH_BASE[code] as usize - 3;
        let mut k = 0;
        while k < 1 << LENGTH_EXTRA[code] {
            table[base + k] = code as u8;
            k += 1;
        }
        code += 1;
    }
    // Length 258 has its own code without extra bits.
    table[255] = 28;
    table
};

/// The distance symbol of `d = distance - 1`: entry `d` for `d < 256`,
/// entry `256 + (d >> 7)` above (zlib's `_dist_code`).
static DIST_SYMBOL: [u8; 512] = {
    let mut table = [0u8; 512];
    let mut code = 0;
    while code < 30 {
        let base = DIST_BASE[code] as usize - 1;
        let mut k = 0;
        while k < 1 << DIST_EXTRA[code] {
            let d = base + k;
            if d < 256 {
                table[d] = code as u8;
            } else {
                table[256 + (d >> 7)] = code as u8;
            }
            k += 1;
        }
        code += 1;
    }
    table
};

#[inline(always)]
fn dist_symbol(d: usize) -> usize {
    let index = if d < 256 { d } else { 256 + (d >> 7) };
    usize::from(DIST_SYMBOL[index & 511])
}

/// The fixed literal/length code lengths (RFC 1951 section 3.2.6).
const FIXED_LITLEN_LENS: [u8; 288] = {
    let mut lens = [0u8; 288];
    let mut i = 0;
    while i < 288 {
        lens[i] = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
        i += 1;
    }
    lens
};
static FIXED_LITLEN_CODES: [u16; 288] = canonical_codes(&FIXED_LITLEN_LENS);
/// The fixed distance code: 5 bits for each of the 32 symbols.
const FIXED_DIST_LENS: [u8; 30] = [5; 30];
static FIXED_DIST_CODES: [u16; 30] = canonical_codes(&FIXED_DIST_LENS);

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

/// The symbols of the current block and their frequencies.
///
/// A symbol is a `u32`: a literal byte below 256, or a match as
/// `distance << 8 | (length - 3)` with a distance of at least 1.
#[derive(Clone)]
pub(super) struct Block {
    symbols: Vec<u32>,
    litlen_freq: [u32; LITLEN_CODES],
    dist_freq: [u32; DIST_CODES],
}

impl core::fmt::Debug for Block {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Block")
            .field("symbols", &self.symbols.len())
            .finish_non_exhaustive()
    }
}

impl Block {
    pub(super) fn new() -> Self {
        let mut block = Self {
            symbols: Vec::with_capacity(BLOCK_SYMBOLS),
            litlen_freq: [0; LITLEN_CODES],
            dist_freq: [0; DIST_CODES],
        };
        block.litlen_freq[END_OF_BLOCK] = 1;
        block
    }

    pub(super) fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    pub(super) fn is_full(&self) -> bool {
        self.symbols.len() >= BLOCK_SYMBOLS
    }

    #[inline(always)]
    pub(super) fn literal(&mut self, byte: u8) {
        self.symbols.push(u32::from(byte));
        self.litlen_freq[usize::from(byte)] += 1;
    }

    /// Records a match of `length` (3 to 258) at `distance` (1 to 32768).
    #[inline(always)]
    pub(super) fn matched(&mut self, length: usize, distance: usize) {
        debug_assert!((3..=258).contains(&length));
        debug_assert!((1..=32768).contains(&distance));
        let symbol = (distance << 8 | (length - 3)) as u32;
        self.symbols.push(symbol);
        let length_symbol = usize::from(LENGTH_SYMBOL[(length - 3) & 255]);
        self.litlen_freq[257 + length_symbol] += 1;
        self.dist_freq[dist_symbol(distance - 1)] += 1;
    }

    fn clear(&mut self) {
        self.symbols.clear();
        self.litlen_freq = [0; LITLEN_CODES];
        self.litlen_freq[END_OF_BLOCK] = 1;
        self.dist_freq = [0; DIST_CODES];
    }

    /// The bits of the extra fields of the block's lengths and distances.
    fn extra_bits(&self) -> u64 {
        let lengths = self.litlen_freq[257..]
            .iter()
            .zip(LENGTH_EXTRA)
            .map(|(&f, e)| u64::from(f) * u64::from(e));
        let distances = self
            .dist_freq
            .iter()
            .zip(DIST_EXTRA)
            .map(|(&f, e)| u64::from(f) * u64::from(e));
        lengths.sum::<u64>() + distances.sum::<u64>()
    }

    /// The bits of the symbols' codes under the given code lengths.
    fn code_bits(&self, litlen: &[u8], dist: &[u8]) -> u64 {
        let l = self.litlen_freq.iter().zip(litlen);
        let d = self.dist_freq.iter().zip(dist);
        l.chain(d)
            .map(|(&f, &len)| u64::from(f) * u64::from(len))
            .sum()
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
        let extra = self.extra_bits();
        let fixed_bits =
            3 + self.code_bits(&FIXED_LITLEN_LENS[..LITLEN_CODES], &FIXED_DIST_LENS) + extra;
        let dynamic = Dynamic::new(self);
        let dynamic_bits = 3
            + dynamic.header_bits
            + self.code_bits(&dynamic.litlen_lens[..LITLEN_CODES], &dynamic.dist_lens)
            + extra;
        let stored_bits = raw.map(|raw| stored_bits(raw.len(), w.bit_offset()));

        let use_fixed = fixed_bits <= dynamic_bits;
        let best = fixed_bits.min(dynamic_bits);
        match raw {
            Some(raw) if stored_bits.is_some_and(|bits| bits <= best) => {
                write_stored(w, out, raw, last);
            }
            _ if use_fixed => {
                w.put(out, u64::from(last) | 1 << 1, 3);
                self.write_symbols(
                    w,
                    out,
                    &FIXED_LITLEN_CODES,
                    &FIXED_LITLEN_LENS,
                    &FIXED_DIST_CODES,
                    &FIXED_DIST_LENS,
                );
            }
            _ => {
                w.put(out, u64::from(last) | 2 << 1, 3);
                dynamic.write_header(w, out);
                let litlen_codes = canonical_codes(&dynamic.litlen_lens);
                let dist_codes = canonical_codes(&dynamic.dist_lens);
                self.write_symbols(
                    w,
                    out,
                    &litlen_codes,
                    &dynamic.litlen_lens,
                    &dist_codes,
                    &dynamic.dist_lens,
                );
            }
        }
        self.clear();
    }

    /// Writes the symbols and the end of block with the given codes.
    fn write_symbols(
        &self,
        w: &mut BitWriter,
        out: &mut Vec<u8>,
        litlen_codes: &[u16; 288],
        litlen_lens: &[u8; 288],
        dist_codes: &[u16; 30],
        dist_lens: &[u8; 30],
    ) {
        for &symbol in &self.symbols {
            if symbol < 256 {
                let s = symbol as usize;
                let code = u64::from(litlen_codes[s]);
                w.put(out, code, u32::from(litlen_lens[s]));
            } else {
                let length = (symbol & 0xff) as usize;
                let ls = usize::from(LENGTH_SYMBOL[length]);
                let code = u64::from(litlen_codes[257 + ls]);
                let bits = u32::from(litlen_lens[257 + ls]);
                let extra = (length + 3 - usize::from(LENGTH_BASE[ls])) as u64;
                let extra_bits = u32::from(LENGTH_EXTRA[ls]);
                w.put(out, code | extra << bits, bits + extra_bits);

                let d = (symbol >> 8) as usize - 1;
                let ds = dist_symbol(d);
                let code = u64::from(dist_codes[ds]);
                let bits = u32::from(dist_lens[ds]);
                let extra = (d + 1 - usize::from(DIST_BASE[ds])) as u64;
                let extra_bits = u32::from(DIST_EXTRA[ds]);
                w.put(out, code | extra << bits, bits + extra_bits);
            }
        }
        w.put(
            out,
            u64::from(litlen_codes[END_OF_BLOCK]),
            u32::from(litlen_lens[END_OF_BLOCK]),
        );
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
        write_stored_block(w, out, &[], last);
    }
    while let Some(chunk) = chunks.next() {
        let is_last = last && chunks.peek().is_none();
        write_stored_block(w, out, chunk, is_last);
    }
}

fn write_stored_block(w: &mut BitWriter, out: &mut Vec<u8>, data: &[u8], last: bool) {
    debug_assert!(data.len() <= MAX_STORED);
    w.put(out, u64::from(last), 3);
    w.align(out);
    let len = data.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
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
    fn new(block: &Block) -> Self {
        let mut litlen_lens = [0u8; 288];
        build_lengths(&block.litlen_freq, 15, &mut litlen_lens[..LITLEN_CODES]);
        let mut dist_lens = [0u8; 30];
        build_lengths(&block.dist_freq, 15, &mut dist_lens);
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

    #[test]
    fn symbol_tables() {
        for length in 3..=258usize {
            let s = usize::from(LENGTH_SYMBOL[length - 3]);
            let base = usize::from(LENGTH_BASE[s]);
            assert!(base <= length);
            assert!(length - base < 1 << LENGTH_EXTRA[s], "length {length}");
        }
        assert_eq!(LENGTH_SYMBOL[255], 28);
        assert_eq!(LENGTH_SYMBOL[254], 27);
        for distance in 1..=32768usize {
            let s = dist_symbol(distance - 1);
            let base = usize::from(DIST_BASE[s]);
            assert!(base <= distance);
            assert!(distance - base < 1 << DIST_EXTRA[s], "dist {distance}");
        }
    }

    #[test]
    fn fixed_codes() {
        // RFC 1951 section 3.2.6: literal 0 is 00110000, 144 is 110010000,
        // 256 is 0000000 and 280 is 11000000.
        let check = |symbol: usize, code: u16, len: u32| {
            assert_eq!(u32::from(FIXED_LITLEN_LENS[symbol]), len);
            let reversed = code.reverse_bits() >> (16 - len);
            assert_eq!(FIXED_LITLEN_CODES[symbol], reversed, "{symbol}");
        };
        check(0, 0b0011_0000, 8);
        check(143, 0b1011_1111, 8);
        check(144, 0b1_1001_0000, 9);
        check(255, 0b1_1111_1111, 9);
        check(256, 0, 7);
        check(279, 0b001_0111, 7);
        check(280, 0b1100_0000, 8);
        assert_eq!(FIXED_DIST_CODES[1], 0b10000);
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
        let dynamic = Dynamic::new(&block);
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
        let dynamic = Dynamic::new(&block);
        assert_eq!(dynamic.hdist, 2);
        assert_eq!(dynamic.dist_lens[..2], [1, 1]);
    }
}
