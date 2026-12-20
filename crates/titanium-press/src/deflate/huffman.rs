//! Table-driven decoding of the canonical Huffman codes of DEFLATE.
//!
//! A table is indexed by the next input bits (least significant bit
//! first). Its primary part covers the codes up to `root` bits; longer
//! codes go through subtables, which the primary entry points to. Every
//! entry packs what the decoder needs into one `u32`:
//!
//! | Bits | Meaning |
//! |---|---|
//! | 0..=7 | bits to consume: code length plus extra bits |
//! | 8..=11 | code length (subtable index width for a pointer) |
//! | 12 | end of block |
//! | 13 | subtable pointer |
//! | 14 | exceptional: pointer, end of block or invalid |
//! | 15 | literal |
//! | 16..=31 | literal, length or distance base, or subtable start |
//!
//! Lengths in a subtable entry count the bits after the primary index.
//! The primary part is filled like libdeflate's tables: each code up to
//! `root` bits is written once, shortest first, and the filled part is
//! doubled by copying before the next length, which repeats the shorter
//! codes. A table of a small block costs little more than a copy of its
//! primary part. The subtables follow zlib's `inflate_table`, and the
//! table sizes zlib's `enough` (`examples/enough.c`).

use super::DecodeError;

/// The entry is a literal byte.
pub(crate) const LITERAL: u32 = 1 << 15;
/// The entry is a subtable pointer, the end of block or invalid.
pub(crate) const EXCEPTIONAL: u32 = 1 << 14;
/// The entry points to a subtable.
pub(crate) const SUBTABLE: u32 = 1 << 13;
/// The entry is the end-of-block code.
pub(crate) const END_OF_BLOCK: u32 = 1 << 12;

/// Primary index width of the literal/length table.
pub(crate) const LITLEN_BITS: u32 = 11;
/// Size of the literal/length table with subtables (`enough 288 11 15`).
pub(crate) const LITLEN_ENOUGH: usize = 2342;
/// Primary index width of the distance table.
pub(crate) const DIST_BITS: u32 = 8;
/// Size of the distance table with subtables (`enough 32 8 15`).
pub(crate) const DIST_ENOUGH: usize = 402;
/// Index width of the code length code table, which needs no subtables.
pub(crate) const PRECODE_BITS: u32 = 7;
/// Size of the code length code table.
pub(crate) const PRECODE_ENOUGH: usize = 1 << PRECODE_BITS;

/// The longest code length DEFLATE allows.
const MAX_LEN: usize = 15;

/// An entry for a code that is not part of the code; one bit long, so
/// that any available bit reports it.
const INVALID: u32 = EXCEPTIONAL | (1 << 8) | 1;

/// Base lengths of the length symbols 257..=285.
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
/// Extra bits of the length symbols 257..=285.
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// Base distances of the distance symbols 0..=29.
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
/// Extra bits of the distance symbols 0..=29.
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

/// Entry templates of the literal/length symbols: the entry minus its
/// code length.
pub(crate) static LITLEN_TEMPLATES: [u32; 288] = litlen_templates();
/// Entry templates of the distance symbols.
pub(crate) static DIST_TEMPLATES: [u32; 32] = dist_templates();
/// Entry templates of the code length symbols; 16, 17 and 18 carry their
/// repeat count bits as extra bits.
pub(crate) static PRECODE_TEMPLATES: [u32; 19] = precode_templates();

const fn litlen_templates() -> [u32; 288] {
    let mut t = [EXCEPTIONAL; 288];
    let mut s = 0;
    while s < 256 {
        t[s] = LITERAL | ((s as u32) << 16);
        s += 1;
    }
    t[256] = EXCEPTIONAL | END_OF_BLOCK;
    let mut i = 0;
    while i < 29 {
        t[257 + i] = ((LENGTH_BASE[i] as u32) << 16) | LENGTH_EXTRA[i] as u32;
        i += 1;
    }
    t
}

const fn dist_templates() -> [u32; 32] {
    let mut t = [EXCEPTIONAL; 32];
    let mut i = 0;
    while i < 30 {
        t[i] = ((DIST_BASE[i] as u32) << 16) | DIST_EXTRA[i] as u32;
        i += 1;
    }
    t
}

const fn precode_templates() -> [u32; 19] {
    let mut t = [0u32; 19];
    let mut s = 0;
    while s < 19 {
        t[s] = (s as u32) << 16;
        s += 1;
    }
    t[16] |= 2;
    t[17] |= 3;
    t[18] |= 7;
    t
}

/// The code lengths of the fixed literal/length code (RFC 1951 3.2.6).
pub(crate) const fn fixed_litlen_lengths() -> [u8; 288] {
    let mut l = [8u8; 288];
    let mut s = 144;
    while s < 256 {
        l[s] = 9;
        s += 1;
    }
    while s < 280 {
        l[s] = 7;
        s += 1;
    }
    l
}

/// Which incomplete codes a table accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The code length code: it must be complete.
    Precode,
    /// Literal/length and distance codes: like zlib, a single code of
    /// one bit and (for distances) an empty code are accepted.
    Symbols,
}

/// Bits to consume for an entry.
#[inline(always)]
pub(crate) const fn total_bits(entry: u32) -> u32 {
    entry & 0xff
}

/// The code length of an entry.
#[inline(always)]
pub(crate) const fn code_bits(entry: u32) -> u32 {
    (entry >> 8) & 0xf
}

/// The value of an entry.
#[inline(always)]
pub(crate) const fn value(entry: u32) -> u32 {
    entry >> 16
}

/// The low `n` bits set, for `n < 64`.
#[inline(always)]
pub(crate) const fn mask(n: u32) -> u64 {
    (1u64 << n) - 1
}

/// Builds the decoding table of the code with the code lengths `lens`
/// (symbol `s` has length `lens[s]`, 0 if unused) into `table`.
///
/// Returns whether the code is empty (no symbol has a length); every
/// lookup in an empty table finds an invalid entry.
pub(crate) fn build(
    table: &mut [u32],
    lens: &[u8],
    root: u32,
    templates: &[u32],
    kind: Kind,
) -> Result<bool, DecodeError> {
    let mut count = [0u16; MAX_LEN + 1];
    for &len in lens {
        count[usize::from(len) & MAX_LEN] += 1;
    }
    let root_size = 1usize << root;
    let mut max = MAX_LEN;
    while max > 0 && count[max] == 0 {
        max -= 1;
    }
    if max == 0 {
        if kind == Kind::Precode {
            return Err(DecodeError::InvalidCodeLengths);
        }
        table[..root_size].fill(INVALID);
        return Ok(true);
    }
    let mut min = 1;
    while count[min] == 0 {
        min += 1;
    }
    if min > root as usize {
        return Err(DecodeError::InvalidCodeLengths);
    }
    let mut left: i32 = 1;
    for &c in &count[1..] {
        left <<= 1;
        left -= i32::from(c);
        if left < 0 {
            return Err(DecodeError::InvalidCodeLengths);
        }
    }
    if left > 0 {
        if kind == Kind::Precode || max != 1 {
            return Err(DecodeError::InvalidCodeLengths);
        }
        // A single one-bit code: the other half of the table is invalid.
        table[..root_size].fill(INVALID);
    }

    // Symbols sorted by code length, then by value: canonical order.
    let mut offsets = [0u16; MAX_LEN + 2];
    for len in 1..=MAX_LEN {
        offsets[len + 1] = offsets[len] + count[len];
    }
    let mut sorted = [0u16; 288];
    for (sym, &len) in lens.iter().enumerate() {
        if len != 0 {
            let slot = &mut offsets[usize::from(len)];
            sorted[usize::from(*slot)] = sym as u16;
            *slot += 1;
        }
    }
    let used_symbols = usize::from(offsets[MAX_LEN + 1]);

    // The codes up to the root length, shortest first. The first 2^len
    // entries hold every code of at most len bits, each repeated with
    // the period of its length: a code of len bits takes the one entry
    // of its bit-reversed value, and doubling the filled part repeats the
    // shorter codes for len + 1. Every entry is written (the incomplete
    // codes were filled with invalid entries above), most by copying.
    let root_len = root as usize;
    let mut huff: u32 = 0; // the current code, bit-reversed
    let mut sym = 0usize;
    let mut filled = 1usize << min.min(root_len);
    for (len, &n) in count
        .iter()
        .enumerate()
        .take(max.min(root_len) + 1)
        .skip(min)
    {
        while filled < 1 << len {
            table.copy_within(..filled, filled);
            filled *= 2;
        }
        let bits = len as u32;
        for _ in 0..n {
            let symbol = usize::from(sorted[sym]);
            table[huff as usize] = templates[symbol] + bits + (bits << 8);
            huff = next_code(huff, len);
            sym += 1;
        }
    }
    while filled < root_size {
        table.copy_within(..filled, filled);
        filled *= 2;
    }

    // Longer codes go through subtables, as in zlib's `inflate_table`:
    // each takes the codes that share its primary index.
    let root_mask = (root_size - 1) as u32;
    let mut next = 0usize; // start of the current subtable
    let mut size = root_size; // its size
    let mut low = u32::MAX; // primary index of the current subtable
    let mut used = root_size;
    while sym < used_symbols {
        let symbol = usize::from(sorted[sym]);
        let len = usize::from(lens[symbol]);
        if huff & root_mask != low {
            next += size;
            // The subtable's index width: enough for the codes left
            // under this primary index.
            let mut curr = len - root_len;
            let mut left: i32 = 1 << curr;
            while curr + root_len < max {
                left -= i32::from(count[curr + root_len]);
                if left <= 0 {
                    break;
                }
                curr += 1;
                left <<= 1;
            }
            size = 1 << curr;
            used += size;
            if used > table.len() {
                return Err(DecodeError::InvalidCodeLengths);
            }
            low = huff & root_mask;
            table[low as usize] =
                EXCEPTIONAL | SUBTABLE | ((next as u32) << 16) | ((curr as u32) << 8) | root;
        }
        let bits = (len - root_len) as u32;
        let entry = templates[symbol] + bits + (bits << 8);
        let incr = 1usize << (len - root_len);
        let base = next + (huff as usize >> root_len);
        let mut fill = size;
        loop {
            fill -= incr;
            table[base + fill] = entry;
            if fill == 0 {
                break;
            }
        }
        huff = next_code(huff, len);
        count[len] -= 1;
        sym += 1;
    }
    Ok(false)
}

/// The bit-reversed code after `huff` among the codes of `len` bits.
#[inline(always)]
fn next_code(huff: u32, len: usize) -> u32 {
    let mut inc = 1u32 << (len - 1);
    while huff & inc != 0 {
        inc >>= 1;
    }
    if inc == 0 {
        0
    } else {
        (huff & (inc - 1)) + inc
    }
}

/// Looks up the code at the start of `bits`, of which `avail` are valid.
///
/// Returns the entry and the bits of the primary index it lies behind
/// (0, or `root` for a subtable entry), or `None` if more bits are
/// needed to know the code.
#[inline]
pub(crate) fn peek(table: &[u32], root: u32, bits: u64, avail: u32) -> Option<(u32, u32)> {
    let entry = table[(bits & mask(root)) as usize];
    if entry & SUBTABLE != 0 {
        let start = value(entry) as usize;
        let sub = table[start + ((bits >> root) & mask(code_bits(entry))) as usize];
        (root + code_bits(sub) <= avail).then_some((sub, root))
    } else {
        (code_bits(entry) <= avail).then_some((entry, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decodes `bits` (LSB first) completely with a table.
    fn decode_all(table: &[u32], root: u32, mut bits: u64, mut avail: u32) -> Vec<u32> {
        let mut out = Vec::new();
        while avail > 0 {
            let Some((e, pre)) = peek(table, root, bits, avail) else {
                break;
            };
            let n = pre + code_bits(e);
            out.push(value(e));
            bits >>= n;
            avail -= n;
        }
        out
    }

    #[test]
    fn fixed_code_builds_and_decodes() {
        let mut table = vec![0u32; LITLEN_ENOUGH];
        let lens = fixed_litlen_lengths();
        let empty = build(
            &mut table,
            &lens,
            LITLEN_BITS,
            &LITLEN_TEMPLATES,
            Kind::Symbols,
        )
        .unwrap();
        assert!(!empty);
        // Literal 0 is code 00110000 (8 bits), sent MSB first.
        let code = 0b0011_0000u64.reverse_bits() >> 56;
        let (e, pre) = peek(&table, LITLEN_BITS, code, 8).unwrap();
        assert_eq!((pre, code_bits(e), value(e)), (0, 8, 0));
        assert_ne!(e & LITERAL, 0);
        // End of block is the 7-bit code 0000000.
        let (e, _) = peek(&table, LITLEN_BITS, 0, 7).unwrap();
        assert_ne!(e & END_OF_BLOCK, 0);
        assert!(peek(&table, LITLEN_BITS, 0, 6).is_none());
    }

    #[test]
    fn long_codes_use_subtables() {
        // Lengths 1, 2, ..., 14, 15, 15: complete, with codes past root.
        let mut lens = [0u8; 16];
        for (i, l) in lens.iter_mut().enumerate().take(15) {
            *l = i as u8 + 1;
        }
        lens[15] = 15;
        let tmpl: Vec<u32> = (0..16u32).map(|s| s << 16).collect();
        let mut table = vec![0u32; LITLEN_ENOUGH];
        build(&mut table, &lens, 8, &tmpl, Kind::Symbols).unwrap();
        // The codes are 0, 10, 110, ...: symbol k is k ones then a zero.
        for sym in 0..15u32 {
            let bits = (1u64 << sym) - 1;
            let got = decode_all(&table, 8, bits, sym + 1);
            assert_eq!(got, vec![sym], "symbol {sym}");
        }
        let got = decode_all(&table, 8, (1u64 << 15) - 1, 15);
        assert_eq!(got, vec![15]);
    }

    #[test]
    fn rejects_bad_codes() {
        let tmpl: Vec<u32> = (0..19u32).map(|s| s << 16).collect();
        let mut table = vec![0u32; LITLEN_ENOUGH];
        // Over-subscribed: three codes of one bit.
        let err = build(&mut table, &[1, 1, 1], 7, &tmpl, Kind::Symbols);
        assert_eq!(err, Err(DecodeError::InvalidCodeLengths));
        // Incomplete with a two-bit code.
        let err = build(&mut table, &[2, 0, 0], 7, &tmpl, Kind::Symbols);
        assert_eq!(err, Err(DecodeError::InvalidCodeLengths));
        // A single one-bit code is accepted, except for the precode.
        assert_eq!(
            build(&mut table, &[0, 1], 7, &tmpl, Kind::Symbols),
            Ok(false)
        );
        assert_eq!(decode_all(&table, 7, 0, 1), vec![1]);
        let (e, _) = peek(&table, 7, 1, 1).unwrap();
        assert_eq!(e, INVALID);
        let err = build(&mut table, &[0, 1], 7, &tmpl, Kind::Precode);
        assert_eq!(err, Err(DecodeError::InvalidCodeLengths));
        // Empty codes.
        assert_eq!(
            build(&mut table, &[0; 4], 7, &tmpl, Kind::Symbols),
            Ok(true)
        );
        let err = build(&mut table, &[0; 4], 7, &tmpl, Kind::Precode);
        assert_eq!(err, Err(DecodeError::InvalidCodeLengths));
    }

    /// Random complete codes: split random leaves of a code tree until
    /// it has `n` leaves, then decode every symbol through the table.
    #[test]
    fn random_complete_codes_fit_and_decode() {
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for trial in 0..3000 {
            let (syms, root, size, tmpl): (usize, u32, usize, &[u32]) = if trial % 2 == 0 {
                (288, LITLEN_BITS, LITLEN_ENOUGH, &LITLEN_TEMPLATES)
            } else {
                (32, DIST_BITS, DIST_ENOUGH, &DIST_TEMPLATES)
            };
            let n = 2 + rand(syms - 1);
            let mut leaves = vec![0u8];
            while leaves.len() < n {
                let k = rand(leaves.len());
                if leaves[k] < 15 {
                    leaves[k] += 1;
                    leaves.push(leaves[k]);
                } else if leaves.iter().all(|&l| l == 15) {
                    break;
                }
            }
            let mut lens = vec![0u8; syms];
            let mut order: Vec<usize> = (0..syms).collect();
            for i in (1..syms).rev() {
                order.swap(i, rand(i + 1));
            }
            for (leaf, &sym) in leaves.iter().zip(&order) {
                lens[sym] = *leaf;
            }
            let mut table = vec![0u32; size];
            build(&mut table, &lens, root, tmpl, Kind::Symbols).unwrap();
            // Canonical codes: decode each symbol's code.
            let mut next = [0u32; 17];
            let mut code = 0u32;
            for (len, slot) in next.iter_mut().enumerate().take(16).skip(1) {
                let count = lens.iter().filter(|&&l| usize::from(l) == len).count() as u32;
                *slot = code;
                code = (code + count) << 1;
            }
            for (sym, &len) in lens.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let c = next[usize::from(len)];
                next[usize::from(len)] += 1;
                let bits = u64::from(c.reverse_bits() >> (32 - u32::from(len)));
                let (e, pre) = peek(&table, root, bits, u32::from(len)).unwrap();
                assert_eq!(pre + code_bits(e), u32::from(len));
                assert_eq!(e & !0xfff, tmpl[sym] & !0xfff, "symbol {sym}");
            }
        }
    }

    /// Every 15-bit pattern starts with exactly one code word of a
    /// complete code; the table must find it, wherever the doubling and
    /// the subtables put its entry.
    #[test]
    fn every_bit_pattern_finds_its_code() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for trial in 0..200 {
            let (syms, root, size, tmpl): (usize, u32, usize, &[u32]) = if trial % 2 == 0 {
                (288, LITLEN_BITS, LITLEN_ENOUGH, &LITLEN_TEMPLATES)
            } else {
                (32, DIST_BITS, DIST_ENOUGH, &DIST_TEMPLATES)
            };
            // Split random leaves of a code tree, as above.
            let n = 2 + rand(syms - 1);
            let mut leaves = vec![0u8];
            while leaves.len() < n {
                let k = rand(leaves.len());
                if leaves[k] < 15 {
                    leaves[k] += 1;
                    leaves.push(leaves[k]);
                } else if leaves.iter().all(|&l| l == 15) {
                    break;
                }
            }
            let mut lens = vec![0u8; syms];
            for (sym, &leaf) in leaves.iter().enumerate() {
                lens[(sym * 7 + trial) % syms] = leaf;
            }
            // Stale entries would survive from an earlier table.
            let mut table = vec![u32::MAX; size];
            build(&mut table, &lens, root, tmpl, Kind::Symbols).unwrap();
            let mut codes = std::collections::HashMap::new();
            let mut next = [0u32; 17];
            let mut code = 0u32;
            for (len, slot) in next.iter_mut().enumerate().take(16).skip(1) {
                let count = lens.iter().filter(|&&l| usize::from(l) == len).count() as u32;
                *slot = code;
                code = (code + count) << 1;
            }
            for (sym, &len) in lens.iter().enumerate() {
                if len != 0 {
                    let c = next[usize::from(len)];
                    next[usize::from(len)] += 1;
                    let reversed = c.reverse_bits() >> (32 - u32::from(len));
                    codes.insert((reversed, u32::from(len)), sym);
                }
            }
            for pattern in 0..1u32 << 15 {
                let (e, pre) = peek(&table, root, u64::from(pattern), 15).unwrap();
                let len = pre + code_bits(e);
                let sym = codes[&(pattern & ((1 << len) - 1), len)];
                assert_eq!(e & !0xfff, tmpl[sym] & !0xfff, "{trial} {pattern}");
            }
        }
    }
}
