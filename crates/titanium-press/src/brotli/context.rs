//! The contexts of literals and distances (RFC 7932 section 7).

/// The context IDs of literals.
pub(super) const LITERAL_CONTEXTS: usize = 64;
/// The context IDs of distances.
pub(super) const DISTANCE_CONTEXTS: usize = 4;

/// The tables of the last byte and of the one before it, for each context
/// mode. The context ID is the bitwise or of an entry of each.
pub(super) static LITERAL: [[[u8; 256]; 2]; 4] = [
    [lsb6(), [0; 256]],
    [msb6(), [0; 256]],
    [utf8_last(), utf8_second()],
    [signed(3), signed(0)],
];

/// The context ID of a distance after a copy of `len` bytes.
pub(super) const fn distance(len: u32) -> usize {
    match len {
        0..=2 => 0,
        3 => 1,
        4 => 2,
        _ => 3,
    }
}

const fn lsb6() -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = byte as u8 & 0x3f;
        byte += 1;
    }
    table
}

const fn msb6() -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = byte as u8 >> 2;
        byte += 1;
    }
    table
}

/// `Lut0` of the RFC: the class of the last byte.
const fn utf8_last() -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let b = byte as u8;
        table[byte] = match b {
            b'\t' | b'\n' | b'\r' => 4,
            0..=0x1f | 0x7f => 0,
            b' ' => 8,
            b'"' => 16,
            b'%' => 20,
            b'\'' => 16,
            b'(' | b'<' | b'[' | b'{' => 24,
            b')' | b'>' | b']' | b'}' => 28,
            b',' | b':' | b';' => 32,
            b'.' => 36,
            b'=' => 40,
            b'0'..=b'9' => 44,
            b'A' | b'E' | b'I' | b'O' | b'U' => 48,
            b'A'..=b'Z' => 52,
            b'a' | b'e' | b'i' | b'o' | b'u' => 56,
            b'a'..=b'z' => 60,
            0x21..=0x7e => 12,
            // The continuation bytes, then the first bytes of a character.
            0x80..=0xbf => b & 1,
            0xc0..=0xff => 2 | (b & 1),
        };
        byte += 1;
    }
    table
}

/// `Lut1` of the RFC: the class of the byte before it.
const fn utf8_second() -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        table[byte] = match byte as u8 {
            0..=b' ' | 0x7f..=0xdf => 0,
            b'0'..=b'9' | b'A'..=b'Z' | 0xe0..=0xff => 2,
            b'a'..=b'z' => 3,
            0x21..=0x7e => 1,
        };
        byte += 1;
    }
    table
}

/// `Lut2` of the RFC: how large a byte is as a signed number, shifted.
const fn signed(shift: u32) -> [u8; 256] {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let class = match byte as u8 {
            0 => 0,
            1..=15 => 1,
            16..=63 => 2,
            64..=127 => 3,
            128..=191 => 4,
            192..=239 => 5,
            240..=254 => 6,
            255 => 7,
        };
        table[byte] = class << shift;
        byte += 1;
    }
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checksum::Crc32;

    #[test]
    fn the_tables_have_the_check_values_of_the_rfc() {
        assert_eq!(Crc32::checksum(&LITERAL[2][0]), 0x8e91_efb7);
        assert_eq!(Crc32::checksum(&LITERAL[2][1]), 0xd01a_32f4);
        assert_eq!(Crc32::checksum(&LITERAL[3][1]), 0x0dd7_a0d6);
        for byte in 0..256 {
            assert_eq!(LITERAL[3][0][byte], LITERAL[3][1][byte] << 3);
            assert_eq!(usize::from(LITERAL[0][0][byte]), byte % 64);
            assert_eq!(usize::from(LITERAL[1][0][byte]), byte / 4);
        }
        for [last, second] in &LITERAL {
            for last in last {
                assert!(
                    second
                        .iter()
                        .all(|s| usize::from(last | s) < LITERAL_CONTEXTS)
                );
            }
        }
    }

    #[test]
    fn distances_have_a_context_by_length() {
        assert_eq!([2, 3, 4, 5, 6, 1000].map(distance), [0, 1, 2, 3, 3, 3]);
    }
}
