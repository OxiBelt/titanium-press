//! Looks for the places where a block may start.
//!
//! Every block starts with the same 48 bits, [`BLOCK_START`], at any bit of
//! the input. Other data has them only by chance, once in about 2^48 bits,
//! or because someone put them there.

use core::ops::Range;

use crate::bzip2::BLOCK_START;

/// The bytes that are looked through at a time.
const STRIDE: usize = 64;

/// The second and the third byte of the 48 bits, for each of the eight
/// places in the first byte where they can start.
const PAIRS: [[u8; 2]; 8] = {
    let mut pairs = [[0; 2]; 8];
    let mut bit = 0;
    while bit < 8 {
        pairs[bit] = [
            (BLOCK_START >> (32 + bit)) as u8,
            (BLOCK_START >> (24 + bit)) as u8,
        ];
        bit += 1;
    }
    pairs
};

/// For each value of the second, the third and the fourth byte: the places in
/// the first byte where the 48 bits can start, as a set of bits.
const PLACES: [[u8; 256]; 3] = {
    let mut places = [[0; 256]; 3];
    let mut i = 0;
    while i < 24 {
        let (byte, bit) = (i / 8, i % 8);
        let value = (BLOCK_START >> (32 - 8 * byte + bit)) as u8;
        places[byte][value as usize] |= 1 << bit;
        i += 1;
    }
    places
};

/// The places where a block may start, as numbers of bits, among those in
/// the bytes `range` of `input`.
pub(super) fn starts(input: &[u8], range: Range<usize>) -> impl Iterator<Item = u64> {
    let end = range.end.min(input.len());
    let blocks = (range.start..end).step_by(STRIDE);
    let blocks = blocks.filter(|&at| may_have_starts(&input[at..]));
    blocks.flat_map(move |at| {
        let words = (at..end.min(at + STRIDE)).map(|at| (at, word_at(input, at)));
        let words = words.filter(|&(_, word)| may_have_start(word));
        words.flat_map(|(at, word)| {
            let bits = (0..8).filter(move |bit| word << bit >> 16 == BLOCK_START);
            bits.map(move |bit| 8 * at as u64 + bit)
        })
    })
}

/// The 64 bits from the byte `at` on; zeros follow the input. The last of
/// the 48 bits is a one, so they are never found behind the input.
pub(super) fn word_at(input: &[u8], at: usize) -> u64 {
    let rest = input.get(at..).unwrap_or_default();
    match rest.first_chunk() {
        Some(bytes) => u64::from_be_bytes(*bytes),
        None => {
            let mut bytes = [0; 8];
            bytes[..rest.len()].copy_from_slice(rest);
            u64::from_be_bytes(bytes)
        }
    }
}

/// Whether three of the bytes are such that a block may start in the first
/// one. This is quick for input that has two of them everywhere, too.
fn may_have_start(word: u64) -> bool {
    let [_, second, third, fourth, ..] = word.to_be_bytes().map(usize::from);
    let [seconds, thirds, fourths] = &PLACES;
    seconds[second] & thirds[third] & fourths[fourth] != 0
}

/// Whether two of the bytes after one of the next [`STRIDE`] are such that
/// a block may start in that one. They seldom are.
#[inline]
fn may_have_starts(input: &[u8]) -> bool {
    let Some(block) = input.first_chunk::<{ STRIDE + 2 }>() else {
        return true;
    };
    // Zero if one of the pairs fits. The compiler can use vectors for this.
    let mut least = 0xff;
    for (second, third) in block[1..].iter().zip(&block[2..]) {
        for pair in PAIRS {
            least = least.min((second ^ pair[0]) | (third ^ pair[1]));
        }
    }
    least == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_place_is_found_once() {
        const LEN: usize = 200;
        for bit in 0..=8 * LEN - 48 {
            // Ones around it, so that the bits before and after it differ
            // from it as well.
            for fill in [0, 0xff] {
                let mut input = [fill; LEN];
                for i in 0..48 {
                    let mask = 0x80 >> ((bit + i) % 8);
                    let byte = &mut input[(bit + i) / 8];
                    *byte &= !mask;
                    if BLOCK_START >> (47 - i) & 1 != 0 {
                        *byte |= mask;
                    }
                }
                let found: Vec<u64> = starts(&input, 0..LEN).collect();
                assert_eq!(found, [bit as u64]);
                // In the part of the input that it starts in.
                let cut = bit / 8;
                assert_eq!(starts(&input, 0..cut).count(), 0);
                assert_eq!(starts(&input, cut..cut + 1).count(), 1);
                assert_eq!(starts(&input, cut + 1..LEN + 9).count(), 0);
                // Not if its end is missing.
                let end = (bit + 47) / 8;
                assert_eq!(starts(&input[..end], 0..LEN).count(), 0);
            }
        }
    }

    #[test]
    fn a_row_of_them_is_found() {
        let start = &BLOCK_START.to_be_bytes()[2..];
        let input = start.repeat(100);
        let found: Vec<u64> = starts(&input, 0..input.len()).collect();
        let wanted: Vec<u64> = (0..100).map(|i| 48 * i).collect();
        assert_eq!(found, wanted);
    }
}
