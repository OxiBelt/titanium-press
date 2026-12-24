//! Strings of bits whose size is known before they go into the stream.

use alloc::vec::Vec;

use crate::deflate::encode::writer::BitWriter;

/// Some bits of the stream, kept apart from it.
#[derive(Clone, Debug, Default)]
pub(super) struct Bits {
    words: Vec<u32>,
    /// The bits behind the words, fewer than 32.
    rest: u64,
    len: u64,
}

impl Bits {
    pub(super) fn clear(&mut self) {
        self.words.clear();
        self.rest = 0;
        self.len = 0;
    }

    /// Appends the `count` low bits of `value`, least significant first.
    /// `count` is at most 32 and `value` has no bits above it.
    pub(super) fn put(&mut self, value: u64, count: u32) {
        debug_assert!(count <= 32 && value >> count == 0);
        let used = self.rest_len();
        self.rest |= value << used;
        self.len += u64::from(count);
        if used + count >= 32 {
            self.words.push(self.rest as u32);
            self.rest >>= 32;
        }
    }

    /// Appends a number from 1 to 256 in the code that RFC 7932 section 9.2
    /// has for the numbers of block types and of prefix codes.
    pub(super) fn put_number(&mut self, number: usize) {
        let rest = (number - 1) as u64;
        if rest == 0 {
            self.put(0, 1);
            return;
        }
        let bits = rest.ilog2();
        self.put(
            1 | u64::from(bits) << 1 | (rest - (1 << bits)) << 4,
            4 + bits,
        );
    }

    /// The number of bits.
    pub(super) const fn len(&self) -> u64 {
        self.len
    }

    /// The number of bits behind the words.
    const fn rest_len(&self) -> u32 {
        (self.len % 32) as u32
    }

    /// Appends these bits to others.
    pub(super) fn append_to(&self, out: &mut Self) {
        for &word in &self.words {
            out.put(u64::from(word), 32);
        }
        out.put(self.rest, self.rest_len());
    }

    /// Writes the bits to the stream.
    pub(super) fn write(&self, w: &mut BitWriter, out: &mut Vec<u8>) {
        for &word in &self.words {
            w.put(out, u64::from(word), 32);
        }
        w.put(out, self.rest, self.rest_len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_continue_the_stream() {
        for before in 0..32 {
            for len in 0..100 {
                let (mut w, mut out) = (BitWriter::new(), Vec::new());
                let (mut expected_w, mut expected) = (BitWriter::new(), Vec::new());
                let mut bits = Bits::default();
                w.put(&mut out, 0, before);
                expected_w.put(&mut expected, 0, before);
                for i in 0..len {
                    let bit = u64::from(i % 3 == 0);
                    bits.put(bit, 1);
                    expected_w.put(&mut expected, bit, 1);
                }
                assert_eq!(bits.len(), len);
                bits.write(&mut w, &mut out);
                w.put(&mut out, 1, 1);
                expected_w.put(&mut expected, 1, 1);
                w.align(&mut out);
                expected_w.align(&mut expected);
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn numbers_have_the_codes_of_the_rfc() {
        for (number, pattern) in [
            (1, "0"),
            (2, "0001"),
            (3, "00011"),
            (4, "10011"),
            (5, "000101"),
            (12, "0110111"),
            (128, "1111111101"),
            (256, "11111111111"),
        ] {
            let mut bits = Bits::default();
            bits.put_number(number);
            assert_eq!(bits.len(), pattern.len() as u64, "{number}");
            let (mut w, mut out) = (BitWriter::new(), Vec::new());
            bits.write(&mut w, &mut out);
            w.align(&mut out);
            out.resize(2, 0);
            let value = u16::from_le_bytes([out[0], out[1]]);
            assert_eq!(value, u16::from_str_radix(pattern, 2).unwrap(), "{number}");
        }
    }
}
