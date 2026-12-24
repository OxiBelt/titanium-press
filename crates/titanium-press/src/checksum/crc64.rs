//! CRC-64 with the reflected polynomial `0xC96C5795D7870F42` (ECMA-182),
//! as the xz format uses it.
//!
//! The code is table-driven, in plain safe Rust: slicing by 8 bytes for
//! short inputs, and otherwise the braid of zlib with [`LANES`] interleaved
//! lanes of 8-byte words. Each lane has a register of its own, so the
//! lookups of one do not wait for those of another. That makes it more than
//! three times as fast as slicing.
//!
//! Every private function here takes and returns the CRC register, the
//! complement of the CRC value.

/// The reflected CRC-64 polynomial.
const POLY: u64 = 0xC96C_5795_D787_0F42;

/// The interleaved lanes of the braid. More of them gain nothing.
const LANES: usize = 5;

/// The slicing tables: `SLICE[k][b]` is the register after byte `b` and
/// then `7 - k` zero bytes, from a zero register, for a byte at offset `k`
/// of a word.
static SLICE: [[u64; 256]; 8] = tables(0);

/// The same with the words of the other lanes in between: byte `b` at
/// offset `k` of a word, carried to the next word of its lane.
static BRAID: [[u64; 256]; 8] = tables(8 * (LANES - 1));

/// `x^(8 * 2^k)` modulo the CRC polynomial for `k` from 0 to 63.
const POWERS: [u64; 64] = powers();

/// An incremental CRC-64 (CRC-64/XZ, the usual check of xz files).
///
/// ```
/// use titanium_press::checksum::Crc64;
///
/// let mut crc = Crc64::new();
/// crc.update(b"1234");
/// crc.update(b"56789");
/// assert_eq!(crc.value(), 0x995D_C9BB_DF19_39FA);
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Crc64 {
    /// The CRC of the bytes so far.
    value: u64,
}

impl Crc64 {
    /// The CRC of the empty input.
    #[must_use]
    pub const fn new() -> Self {
        Self { value: 0 }
    }

    /// Continues from a finished CRC value, as [`Crc64::value`] gives it.
    #[must_use]
    pub const fn from_value(value: u64) -> Self {
        Self { value }
    }

    /// The CRC-64 of `data` in one call.
    #[must_use]
    pub fn checksum(data: &[u8]) -> u64 {
        let mut crc = Self::new();
        crc.update(data);
        crc.value()
    }

    /// Feeds `data`.
    pub fn update(&mut self, data: &[u8]) {
        self.value = !update(!self.value, data);
    }

    /// Feeds `len` bytes of which only the CRC, `next`, is known, so that
    /// parts of a stream can be checksummed apart. The time grows with the
    /// logarithm of `len`.
    ///
    /// ```
    /// use titanium_press::checksum::Crc64;
    ///
    /// let mut crc = Crc64::new();
    /// crc.update(b"1234");
    /// let mut next = Crc64::new();
    /// next.update(b"56789");
    /// crc.append(next, 5);
    /// assert_eq!(crc.value(), Crc64::checksum(b"123456789"));
    /// ```
    pub fn append(&mut self, next: Self, len: u64) {
        self.value = shift(self.value, len) ^ next.value;
    }

    /// The CRC of the bytes fed so far.
    #[must_use]
    pub const fn value(&self) -> u64 {
        self.value
    }
}

/// The register after byte `b`, from a zero register.
const fn byte_crc(b: u64) -> u64 {
    let mut crc = b;
    let mut bit = 0;
    while bit < 8 {
        crc = (crc >> 1) ^ (POLY & (crc & 1).wrapping_neg());
        bit += 1;
    }
    crc
}

/// The tables for the bytes of a word that `gap` more bytes follow before
/// the word that takes up the register.
const fn tables(gap: usize) -> [[u64; 256]; 8] {
    let mut tables = [[0; 256]; 8];
    let mut b = 0;
    while b < 256 {
        // `crc` is byte `b` followed by `zeros` zero bytes.
        let mut crc = byte_crc(b as u64);
        let mut zeros = 0;
        while zeros < gap + 8 {
            if zeros >= gap {
                tables[gap + 7 - zeros][b] = crc;
            }
            crc = (crc >> 8) ^ byte_crc(crc & 0xff);
            zeros += 1;
        }
        b += 1;
    }
    tables
}

/// The word `x`, with its register XORed in, looked up in `tables`.
#[inline(always)]
fn word(tables: &[[u64; 256]; 8], x: u64) -> u64 {
    let entry = |k: usize| tables[k][usize::from((x >> (8 * k)) as u8)];
    entry(0) ^ entry(1) ^ entry(2) ^ entry(3) ^ entry(4) ^ entry(5) ^ entry(6) ^ entry(7)
}

/// Feeds `data` to the register `crc`.
fn update(mut crc: u64, data: &[u8]) -> u64 {
    let (words, rest) = data.as_chunks::<8>();
    let (blocks, tail) = words.as_chunks::<LANES>();
    let words = if let [body @ .., last] = blocks
        && !body.is_empty()
    {
        // Each lane keeps the register of its own words, carried past the
        // other lanes; the last block combines the lanes in order.
        let mut lanes = [0; LANES];
        lanes[0] = crc;
        for block in body {
            let mut x = [0; LANES];
            for ((x, word), lane) in x.iter_mut().zip(block).zip(lanes) {
                *x = u64::from_le_bytes(*word) ^ lane;
            }
            lanes = x.map(|x| word(&BRAID, x));
        }
        crc = 0;
        for (bytes, lane) in last.iter().zip(lanes) {
            crc = word(&SLICE, u64::from_le_bytes(*bytes) ^ crc ^ lane);
        }
        tail
    } else {
        words
    };
    for bytes in words {
        crc = word(&SLICE, u64::from_le_bytes(*bytes) ^ crc);
    }
    for &byte in rest {
        crc = (crc >> 8) ^ SLICE[7][usize::from(crc as u8 ^ byte)];
    }
    crc
}

/// The product of two registers modulo the CRC polynomial, as in
/// `crc32/combine.rs`: the coefficient of `x^63` is in bit 0.
const fn multiply(a: u64, mut b: u64) -> u64 {
    let mut product = 0;
    let mut bit = 64;
    while bit > 0 {
        bit -= 1;
        // `b` is the second factor times `x^(63 - bit)`; bit `bit` of `a`
        // is the coefficient of that power.
        product ^= b & (a >> bit & 1).wrapping_neg();
        b = (b >> 1) ^ (POLY & (b & 1).wrapping_neg());
    }
    product
}

/// Squares `x^8` again and again.
const fn powers() -> [u64; 64] {
    let mut powers = [0; 64];
    let mut power = 1 << 55;
    let mut k = 0;
    while k < 64 {
        powers[k] = power;
        power = multiply(power, power);
        k += 1;
    }
    powers
}

/// The register `crc` after `len` more zero bytes.
fn shift(mut crc: u64, mut len: u64) -> u64 {
    while len != 0 {
        crc = multiply(POWERS[len.trailing_zeros() as usize], crc);
        len &= len - 1;
    }
    crc
}

#[cfg(test)]
mod tests;
