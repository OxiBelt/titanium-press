//! The bit writer: bzip2 fills each byte from its most significant bit on.
//!
//! [`Bits`] appends some bits at a time to the output, for what comes before
//! the symbols of a block. [`Sink`] writes the symbols into space that is
//! reserved once.

use alloc::vec::Vec;

/// Bits that do not fill a byte yet.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::bzip2) struct Bits {
    /// The bits, in the lowest `count` ones of the word.
    word: u64,
    /// Below 8 between two calls.
    count: u32,
}

impl Bits {
    pub(in crate::bzip2) const fn new() -> Self {
        Self { word: 0, count: 0 }
    }

    /// Appends the low `count` bits of `value`, which has no others; at
    /// most 56.
    pub(in crate::bzip2) fn put(&mut self, output: &mut Vec<u8>, value: u64, count: u32) {
        debug_assert!(count <= 56 && value >> count == 0);
        self.word = self.word << count | value;
        self.count += count;
        while self.count >= 8 {
            self.count -= 8;
            output.push((self.word >> self.count) as u8);
        }
        self.word &= (1 << self.count) - 1;
    }

    /// Reserves space in `output` for `bits` more bits and returns a sink
    /// for them.
    pub(super) fn begin<'a>(&self, output: &'a mut Vec<u8>, bits: u64) -> Sink<'a> {
        let start = output.len();
        output.resize(start + (bits / 8) as usize + Sink::MARGIN, 0);
        Sink {
            output: &mut output[start..],
            pos: 0,
            word: self.word,
            count: self.count,
        }
    }

    /// Fills the last byte with zeros.
    pub(in crate::bzip2) fn align(&mut self, output: &mut Vec<u8>) {
        if self.count > 0 {
            self.put(output, 0, 8 - self.count);
        }
    }
}

/// Bits that are followed by some that are already written, from the start
/// of a byte on. The bytes of those are moved by the number of these.
#[cfg(feature = "std")]
impl Bits {
    /// The number of these bits.
    pub(in crate::bzip2) const fn len(self) -> usize {
        self.count as usize
    }

    /// Goes on with the bits that are left over when the first `count` bits
    /// of `bytes` follow, which end in the last byte before some zeros.
    /// Returns the number of whole bytes before them.
    pub(in crate::bzip2) fn skip(&mut self, bytes: &[u8], count: usize) -> usize {
        let count = self.len() + count;
        let whole = count / 8;
        let left = (count % 8) as u32;
        *self = Self {
            word: u64::from(self.moved(bytes, whole)) >> (8 - left),
            count: left,
        };
        whole
    }

    /// Fills `place` with these bits and those of `bytes`, which are as many
    /// bytes or one more.
    pub(in crate::bzip2) fn copy(self, bytes: &[u8], place: &mut [u8]) {
        let mut before = self.word;
        let (words, rest) = place.as_chunks_mut();
        for (to, from) in words.iter_mut().zip(bytes.as_chunks().0) {
            let word = u64::from_be_bytes(*from);
            let both = u128::from(before) << 64 | u128::from(word);
            *to = ((both >> self.count) as u64).to_be_bytes();
            before = word;
        }
        let start = 8 * words.len();
        for (i, to) in rest.iter_mut().enumerate() {
            *to = self.moved(bytes, start + i);
        }
    }

    /// The byte at `index` of what [`Bits::copy`] writes.
    fn moved(self, bytes: &[u8], index: usize) -> u8 {
        let before = match index.checked_sub(1) {
            Some(before) => bytes[before],
            None => self.word as u8,
        };
        let byte = bytes.get(index).copied().unwrap_or(0);
        (u16::from_be_bytes([before, byte]) >> self.count) as u8
    }
}

/// Writes codes into space that is large enough.
pub(super) struct Sink<'a> {
    output: &'a mut [u8],
    pos: usize,
    /// The bits that are not written yet are the lowest `count` ones.
    word: u64,
    count: u32,
}

impl Sink<'_> {
    /// The codes that can be put before the next flush. They have up to 17
    /// bits, and seven more may be left from before.
    pub(super) const CODES: usize = 3;
    /// The space for what is left of the last byte, and for whole writes of
    /// eight.
    const MARGIN: usize = 10;

    /// Puts a code, which has its length in the lowest five bits.
    #[inline(always)]
    pub(super) fn put(&mut self, code: u32) {
        let count = code & 31;
        self.word = self.word << count | u64::from(code >> 5);
        self.count += count;
    }

    /// Writes all whole bytes; there has to be at least one bit.
    #[inline(always)]
    pub(super) fn flush(&mut self) {
        let word = self.word << (64 - self.count);
        self.output[self.pos..self.pos + 8].copy_from_slice(&word.to_be_bytes());
        self.pos += (self.count / 8) as usize;
        self.count %= 8;
    }

    /// Returns the bits that do not fill a byte and the number of reserved
    /// bytes that were not needed.
    pub(super) fn end(self) -> (Bits, usize) {
        let bits = Bits {
            word: self.word & ((1 << self.count) - 1),
            count: self.count,
        };
        (bits, self.output.len() - self.pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_and_codes_follow_each_other() {
        // Codes of 1 to 17 bits, some of them written as bits.
        let codes: Vec<(u32, u32)> = (0..200)
            .map(|i: u32| {
                let len = 1 + i * 7 % 17;
                (i.wrapping_mul(0x9E37_79B9) >> (32 - len), len)
            })
            .collect();
        for start in 0..8 {
            let mut expected = String::from("1").repeat(start);
            let (mut bits, mut output) = (Bits::new(), vec![0xab]);
            bits.put(&mut output, (1 << start) - 1, start as u32);
            for some in codes.chunks(50) {
                let (first, others) = some.split_at(10);
                for &(code, len) in first {
                    bits.put(&mut output, code.into(), len);
                }
                let all = others.iter().map(|(_, len)| u64::from(*len)).sum();
                let mut sink = bits.begin(&mut output, all);
                for three in others.chunks(Sink::CODES) {
                    for &(code, len) in three {
                        sink.put(code << 5 | len);
                    }
                    sink.flush();
                }
                let (left, unused) = sink.end();
                output.truncate(output.len() - unused);
                bits = left;
            }
            for (code, len) in &codes {
                expected += &format!("{code:0width$b}", width = *len as usize);
            }
            bits.align(&mut output);
            bits.align(&mut output);
            expected += &"0".repeat(expected.len().next_multiple_of(8) - expected.len());
            let written: String = output[1..]
                .iter()
                .map(|byte| format!("{byte:08b}"))
                .collect();
            assert_eq!(written, expected, "{start}");
        }
    }

    /// As many as go in at a time, after as many bits as may be left, and
    /// any number of them in the space for so many bits.
    #[test]
    fn the_shortest_and_the_longest_codes_fit() {
        let kinds = (0..8).flat_map(|start| [(start, 1), (start, 17)]);
        for ((start, len), count) in kinds.flat_map(|kind| (1..40).map(move |n| (kind, n))) {
            let first = (1 << start) - 1;
            let (mut one, mut expected) = (Bits::new(), Vec::new());
            one.put(&mut expected, first, start);
            let (mut bits, mut output) = (Bits::new(), Vec::new());
            bits.put(&mut output, first, start);
            let codes: Vec<u32> = (0..count)
                .map(|i| (0x1_ffff - i * i % 7) & ((1 << len) - 1))
                .collect();
            let mut sink = bits.begin(&mut output, u64::from(len * count));
            for some in codes.chunks(Sink::CODES) {
                for &code in some {
                    one.put(&mut expected, code.into(), len);
                    sink.put(code << 5 | len);
                }
                sink.flush();
            }
            let (mut left, unused) = sink.end();
            output.truncate(output.len() - unused);
            one.align(&mut expected);
            left.align(&mut output);
            assert_eq!(output, expected, "{start} {len} {count}");
        }
    }

    #[cfg(feature = "std")]
    #[test]
    fn written_bits_can_be_moved() {
        // The bits of a piece are the last ones of the numbers from 1 on.
        let digit = |i: usize| u64::from((i + 1).count_ones() % 2);
        for start in 0..8 {
            for len in (1..40).chain([63, 64, 65, 127, 128, 200, 1001]) {
                let (mut bits, mut bytes) = (Bits::new(), Vec::new());
                (0..len).for_each(|i| bits.put(&mut bytes, digit(i), 1));
                bits.align(&mut bytes);

                let (mut one, mut expected) = (Bits::new(), Vec::new());
                one.put(&mut expected, (1 << start) - 1, start);
                let before = one;
                (0..len).for_each(|i| one.put(&mut expected, digit(i), 1));

                let mut left = before;
                let whole = left.skip(&bytes, len);
                let mut place = vec![0; whole];
                before.copy(&bytes, &mut place);
                assert_eq!(place, expected, "{start} {len}");
                assert_eq!((left.word, left.count), (one.word, one.count));
            }
        }
    }
}
