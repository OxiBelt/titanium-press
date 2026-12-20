//! The DEFLATE symbol alphabets (RFC 1951 section 3.2.5), the fixed
//! codes and the codes of a block packed for the symbol writer.

use super::huffman::canonical_codes;

/// Literal/length symbols in use: 0-255 literals, 256 end of block,
/// 257-285 lengths.
pub(super) const LITLEN_CODES: usize = 286;
/// Distance symbols in use.
pub(super) const DIST_CODES: usize = 30;
/// The end-of-block symbol.
pub(super) const END_OF_BLOCK: usize = 256;

pub(super) const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
pub(super) const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
pub(super) const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
pub(super) const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// The length symbol (0-28, for codes 257-285) of each length minus 3.
pub(super) static LENGTH_SYMBOL: [u8; 256] = {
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

/// The distance symbol of `d = distance - 1`, below 32768.
#[inline(always)]
pub(super) fn dist_symbol(d: usize) -> usize {
    let index = if d < 256 { d } else { 256 + (d >> 7) };
    usize::from(DIST_SYMBOL[index & 511])
}

/// The fixed literal/length code lengths (RFC 1951 section 3.2.6).
pub(super) const FIXED_LITLEN_LENS: [u8; 288] = {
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
/// The fixed distance code: 5 bits for each of the 32 symbols.
pub(super) const FIXED_DIST_LENS: [u8; 30] = [5; 30];

/// The fixed codes, packed.
pub(super) static FIXED: Packed = Packed::new(&FIXED_LITLEN_LENS, &FIXED_DIST_LENS);

/// The most bits of one packed length entry: a 15-bit code and 5 extra
/// bits.
pub(super) const MAX_LENGTH_BITS: u32 = 15 + 5;
/// The most bits of a distance: a 15-bit code and 13 extra bits.
pub(super) const MAX_DIST_BITS: u32 = 15 + 13;

/// The canonical codes of a block, packed so that the symbol writer
/// takes one entry per literal, length or distance. Each entry holds the
/// bits to write, least significant first, below bit 24 and their number
/// from bit 24.
#[derive(Clone, Debug)]
pub(super) struct Packed {
    /// The code of each literal.
    literal: [u32; 256],
    /// By length minus 3: the code of the length symbol followed by the
    /// extra bits of the length.
    length: [u32; 256],
    /// By distance symbol: the code, with the number of extra bits of the
    /// symbol from bit 28 (the number of code bits stays below 16). The
    /// two entries past the last symbol are unused.
    dist: [u32; 32],
    /// The code of the end of block.
    end_of_block: u32,
}

/// Where the number of bits starts in a [`Packed`] entry.
const COUNT_SHIFT: u32 = 24;
/// Where the number of extra bits starts in a distance entry.
const EXTRA_SHIFT: u32 = 28;

impl Packed {
    /// Packs the canonical codes of the given code lengths.
    pub(super) const fn new(litlen_lens: &[u8; 288], dist_lens: &[u8; DIST_CODES]) -> Self {
        let litlen_codes = canonical_codes(litlen_lens);
        let dist_codes = canonical_codes(dist_lens);
        let mut literal = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            literal[i] = litlen_codes[i] as u32 | (litlen_lens[i] as u32) << COUNT_SHIFT;
            i += 1;
        }
        let mut length = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let symbol = LENGTH_SYMBOL[i] as usize;
            let bits = litlen_lens[257 + symbol] as u32;
            let extra = (i + 3 - LENGTH_BASE[symbol] as usize) as u32;
            let count = bits + LENGTH_EXTRA[symbol] as u32;
            length[i] = litlen_codes[257 + symbol] as u32 | extra << bits | count << COUNT_SHIFT;
            i += 1;
        }
        let mut dist = [0u32; 32];
        let mut i = 0;
        while i < DIST_CODES {
            dist[i] = dist_codes[i] as u32
                | (dist_lens[i] as u32) << COUNT_SHIFT
                | (DIST_EXTRA[i] as u32) << EXTRA_SHIFT;
            i += 1;
        }
        Self {
            literal,
            length,
            dist,
            end_of_block: litlen_codes[END_OF_BLOCK] as u32
                | (litlen_lens[END_OF_BLOCK] as u32) << COUNT_SHIFT,
        }
    }

    /// The code of `byte` and its number of bits, at most 15.
    #[inline(always)]
    pub(super) fn literal(&self, byte: u8) -> (u64, u32) {
        split(self.literal[usize::from(byte)])
    }

    /// The code and extra bits of the length `length_minus_3 + 3` and
    /// their number, at most [`MAX_LENGTH_BITS`].
    #[inline(always)]
    pub(super) fn length(&self, length_minus_3: u8) -> (u64, u32) {
        split(self.length[usize::from(length_minus_3)])
    }

    /// The code and extra bits of `distance` (1 to 32768), whose symbol
    /// ([`dist_symbol`]) is `symbol`, and their number, at most
    /// [`MAX_DIST_BITS`].
    #[inline(always)]
    pub(super) fn distance(&self, distance: u16, symbol: u8) -> (u64, u32) {
        let d = usize::from(distance).wrapping_sub(1) & 0x7fff;
        let entry = self.dist[usize::from(symbol) % 32];
        let bits = entry >> COUNT_SHIFT & 0xf;
        let extra_bits = entry >> EXTRA_SHIFT;
        // The base of a distance symbol is a multiple of its extra range,
        // so the extra bits are the low bits of `d`.
        let extra = d as u64 & ((1 << extra_bits) - 1);
        (u64::from(entry & 0xffff) | extra << bits, bits + extra_bits)
    }

    /// The code of the end of block and its number of bits.
    #[inline(always)]
    pub(super) fn end_of_block(&self) -> (u64, u32) {
        split(self.end_of_block)
    }
}

/// The bits and the bit count of a [`Packed`] entry.
#[inline(always)]
fn split(entry: u32) -> (u64, u32) {
    (u64::from(entry & 0x00ff_ffff), entry >> COUNT_SHIFT)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let codes = canonical_codes(&FIXED_LITLEN_LENS);
        let check = |symbol: usize, code: u16, len: u32| {
            assert_eq!(u32::from(FIXED_LITLEN_LENS[symbol]), len);
            let reversed = code.reverse_bits() >> (16 - len);
            assert_eq!(codes[symbol], reversed, "{symbol}");
        };
        check(0, 0b0011_0000, 8);
        check(143, 0b1011_1111, 8);
        check(144, 0b1_1001_0000, 9);
        check(255, 0b1_1111_1111, 9);
        check(256, 0, 7);
        check(279, 0b001_0111, 7);
        check(280, 0b1100_0000, 8);
        assert_eq!(canonical_codes(&FIXED_DIST_LENS)[1], 0b10000);
        assert_eq!(FIXED.literal(0), (0b0000_1100, 8));
        assert_eq!(FIXED.end_of_block(), (0, 7));
    }

    /// Every packed entry equals the code, then the extra bits, that
    /// RFC 1951 section 3.2.5 gives.
    #[test]
    fn packed_entries_hold_code_and_extra_bits() {
        // Lengths that use every code length from 1 to 15.
        let mut litlen_lens = [0u8; 288];
        for (i, len) in litlen_lens.iter_mut().enumerate().take(LITLEN_CODES) {
            *len = 1 + (i % 15) as u8;
        }
        let mut dist_lens = [0u8; DIST_CODES];
        for (i, len) in dist_lens.iter_mut().enumerate() {
            *len = 15 - (i % 15) as u8;
        }
        let litlen_codes = canonical_codes(&litlen_lens);
        let dist_codes = canonical_codes(&dist_lens);
        let packed = Packed::new(&litlen_lens, &dist_lens);
        for byte in 0..=255u8 {
            let s = usize::from(byte);
            let expected = (u64::from(litlen_codes[s]), u32::from(litlen_lens[s]));
            assert_eq!(packed.literal(byte), expected);
        }
        let end = (
            u64::from(litlen_codes[END_OF_BLOCK]),
            u32::from(litlen_lens[END_OF_BLOCK]),
        );
        assert_eq!(packed.end_of_block(), end);
        for length in 3..=258usize {
            let s = usize::from(LENGTH_SYMBOL[length - 3]);
            let bits = u32::from(litlen_lens[257 + s]);
            let extra = (length - usize::from(LENGTH_BASE[s])) as u64;
            let expected = (
                u64::from(litlen_codes[257 + s]) | extra << bits,
                bits + u32::from(LENGTH_EXTRA[s]),
            );
            assert_eq!(packed.length((length - 3) as u8), expected, "{length}");
            assert!(expected.1 <= MAX_LENGTH_BITS);
        }
        for distance in 1..=32768usize {
            let s = dist_symbol(distance - 1);
            let bits = u32::from(dist_lens[s]);
            let extra = (distance - usize::from(DIST_BASE[s])) as u64;
            let expected = (
                u64::from(dist_codes[s]) | extra << bits,
                bits + u32::from(DIST_EXTRA[s]),
            );
            let distance = (distance & 0xffff) as u16;
            assert_eq!(packed.distance(distance, s as u8), expected, "{distance}");
            assert!(expected.1 <= MAX_DIST_BITS);
        }
    }
}
