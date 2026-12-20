//! Table-driven CRC-32 for short inputs and for what the fold leaves:
//! slicing by 8 bytes, and the braid of zlib (four interleaved lanes of
//! 8-byte words) once there are at least two blocks of 32 bytes.
//!
//! Every function here takes and returns the CRC register, the complement
//! of the CRC value.

use super::POLY;

/// The interleaved lanes of the braid.
const LANES: usize = 4;

/// The slicing tables: `SLICE[k][b]` is the register after byte `b`
/// followed by `k` zero bytes, from a zero register. `SLICE[0]` is the
/// classic byte table.
static SLICE: [[u32; 256]; 8] = slice_tables();

/// The braid tables: `BRAID[k][b]` is byte `b` at offset `k` of a lane
/// word, carried to the start of the lane's next word, `8 * LANES - 1 - k`
/// zero bytes later.
static BRAID: [[u32; 256]; 8] = braid_tables();

/// The register after byte `b`, from a zero register.
const fn byte_crc(b: u32) -> u32 {
    let mut crc = b;
    let mut bit = 0;
    while bit < 8 {
        crc = if crc & 1 == 1 {
            (crc >> 1) ^ POLY
        } else {
            crc >> 1
        };
        bit += 1;
    }
    crc
}

const fn slice_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut b = 0;
    while b < 256 {
        tables[0][b] = byte_crc(b as u32);
        b += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut b = 0;
        while b < 256 {
            let prev = tables[k - 1][b];
            tables[k][b] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            b += 1;
        }
        k += 1;
    }
    tables
}

const fn braid_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0u32; 256]; 8];
    let mut b = 0;
    while b < 256 {
        // `crc` is byte `b` followed by `zeros` zero bytes.
        let mut crc = byte_crc(b as u32);
        let mut zeros = 0;
        while zeros < 8 * LANES {
            let k = 8 * LANES - 1 - zeros;
            if k < 8 {
                tables[k][b] = crc;
            }
            crc = (crc >> 8) ^ byte_crc(crc & 0xff);
            zeros += 1;
        }
        b += 1;
    }
    tables
}

/// The table entry of byte `n` of `x` (least significant first).
#[inline(always)]
fn entry(table: &[u32; 256], x: u64, n: u32) -> u32 {
    table[usize::from((x >> (8 * n)) as u8)]
}

/// The register after the 8-byte word `x`, already XORed with the
/// register, from a zero register.
#[inline(always)]
fn slice_word(x: u64) -> u32 {
    let t = &SLICE;
    entry(&t[7], x, 0)
        ^ entry(&t[6], x, 1)
        ^ entry(&t[5], x, 2)
        ^ entry(&t[4], x, 3)
        ^ entry(&t[3], x, 4)
        ^ entry(&t[2], x, 5)
        ^ entry(&t[1], x, 6)
        ^ entry(&t[0], x, 7)
}

/// The lane word `x` (with its lane register XORed in), carried to the
/// start of the lane's next word.
#[inline(always)]
fn braid_word(x: u64) -> u32 {
    let t = &BRAID;
    entry(&t[0], x, 0)
        ^ entry(&t[1], x, 1)
        ^ entry(&t[2], x, 2)
        ^ entry(&t[3], x, 3)
        ^ entry(&t[4], x, 4)
        ^ entry(&t[5], x, 5)
        ^ entry(&t[6], x, 6)
        ^ entry(&t[7], x, 7)
}

/// Feeds `data` to the register `crc`.
pub(super) fn update(mut crc: u32, data: &[u8]) -> u32 {
    let (words, rest) = data.as_chunks::<8>();
    let (blocks, tail) = words.as_chunks::<LANES>();
    let words = if let [body @ .., last] = blocks
        && !body.is_empty()
    {
        // Each lane keeps the register of its own words, carried past the
        // other lanes; the last block combines the lanes in order.
        let mut lanes = [0u32; LANES];
        lanes[0] = crc;
        for block in body {
            let mut x = [0u64; LANES];
            for ((x, word), lane) in x.iter_mut().zip(block).zip(lanes) {
                *x = u64::from_le_bytes(*word) ^ u64::from(lane);
            }
            lanes = x.map(braid_word);
        }
        crc = 0;
        for (word, lane) in last.iter().zip(lanes) {
            crc = slice_word(u64::from_le_bytes(*word) ^ u64::from(crc ^ lane));
        }
        tail
    } else {
        words
    };
    for word in words {
        crc = slice_word(u64::from_le_bytes(*word) ^ u64::from(crc));
    }
    for &byte in rest {
        crc = (crc >> 8) ^ SLICE[0][usize::from(crc as u8 ^ byte)];
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_table_is_the_bitwise_definition() {
        for b in 0..=255u8 {
            assert_eq!(update(0, &[b]), byte_crc(u32::from(b)));
            assert_eq!(SLICE[0][usize::from(b)], byte_crc(u32::from(b)));
        }
    }

    #[test]
    fn braid_tables_carry_bytes_past_the_other_lanes() {
        // Byte `b` at offset `k` followed by zeros up to the next word of
        // its lane gives the braid table entry.
        for k in 0..8 {
            for b in [1u8, 0x80, 0xff] {
                let mut data = [0u8; 8 * LANES];
                data[k] = b;
                let crc = data[k..].iter().fold(0, |crc, &x| {
                    (crc >> 8) ^ SLICE[0][usize::from(crc as u8 ^ x)]
                });
                assert_eq!(BRAID[k][usize::from(b)], crc, "offset {k} byte {b}");
            }
        }
    }
}
