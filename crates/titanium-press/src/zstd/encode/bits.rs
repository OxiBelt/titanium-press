//! The bit writer of the entropy coded parts of a block.
//!
//! The first bit is the least significant one of the first byte. A decoder
//! reads most of these streams backwards, and a 1 bit after the last bit
//! tells it where they end (RFC 8878 sections 3.1.1.3.2.1.2 and 4.2.2).

/// Collects bits in a register: [`Sink::add`] adds some, and
/// [`Sink::flush`] stores the whole bytes. Neither has a branch.
///
/// The newest bits are the highest ones of the register, so older ones
/// move down to make room. What is below the bits that count means
/// nothing, which allows to add values without a mask.
#[derive(Clone, Copy, Debug)]
pub(super) struct Sink {
    bits: u64,
    /// The number of bits that count, in the lowest byte.
    count: u64,
    /// Where the next byte goes. As it has only 32 bits, the end of what a
    /// flush stores cannot overflow on 64-bit targets, which saves a check.
    pos: u32,
}

impl Sink {
    /// The bits that can be added between two flushes. For those of a
    /// value with `n` higher bits it is `n` less.
    pub(super) const ROOM: u32 = 57;
    /// The bytes that a flush may overwrite after the last one.
    pub(super) const MARGIN: usize = 8;

    /// Writes from the byte `pos` of a slice on. That is a part of a block,
    /// not the whole output, which may be longer than 4 GiB.
    pub(super) const fn new(pos: usize) -> Self {
        debug_assert!(pos <= 1 << 20);
        Self {
            bits: 0,
            count: 0,
            pos: pos as u32,
        }
    }

    /// Adds the `count` low bits of `value`, fewer than 64. Returns
    /// `value` rotated by them: its higher bits have moved down.
    #[inline(always)]
    pub(super) fn add(&mut self, value: u64, count: u32) -> u64 {
        let turned = value.rotate_right(count);
        self.bits = self.bits.wrapping_shr(count) | turned;
        self.count += u64::from(count);
        debug_assert!(
            self.count + u64::from(64 - (turned << count >> count).leading_zeros()) <= 64
        );
        turned
    }

    /// Adds a code, given in the highest bits of `entry`, with its length
    /// in the lowest byte.
    #[inline(always)]
    pub(super) fn add_code(&mut self, entry: u64) {
        self.bits = self.bits.wrapping_shr(entry as u32) | entry;
        self.count = self.count.wrapping_add(entry);
    }

    /// Like [`Sink::add_code`], but leaves the lowest byte of the register
    /// clean, so that all of [`Sink::ROOM`] can be used.
    #[inline(always)]
    pub(super) fn add_last_code(&mut self, entry: u64) {
        self.bits = self.bits.wrapping_shr(entry as u32) | (entry & !0xff);
        self.count = self.count.wrapping_add(entry);
    }

    /// The number of bits since the last flush and those that it left. It
    /// must not be used after [`Sink::add_code`].
    #[inline(always)]
    pub(super) const fn count(&self) -> u32 {
        self.count as u32
    }

    /// Stores the whole bytes of the register. Up to 7 bits stay.
    #[inline(always)]
    pub(super) fn flush(&mut self, out: &mut [u8]) {
        let bits = self.bits.wrapping_shr((self.count as u32).wrapping_neg());
        let pos = self.pos as usize;
        out[pos..pos + 8].copy_from_slice(&bits.to_le_bytes());
        self.pos += self.count as u32 >> 3 & 15;
        self.count &= 7;
    }

    /// Ends a stream that is read forwards, and returns the end of its last
    /// byte.
    pub(super) fn finish(mut self, out: &mut [u8]) -> usize {
        self.flush(out);
        self.pos as usize + usize::from(self.count != 0)
    }

    /// Ends a stream that is read backwards with a 1 bit, and returns the
    /// end of its last byte.
    pub(super) fn close(mut self, out: &mut [u8]) -> usize {
        self.flush(out);
        self.add(1, 1);
        self.finish(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_least_significant_bit_first() {
        let mut out = [0xff; 16];
        let mut sink = Sink::new(1);
        sink.add(0b1, 1);
        sink.add(0b10, 2);
        sink.add(0b1_1111, 5);
        sink.flush(&mut out);
        sink.add(0b11, 2);
        assert_eq!(sink.finish(&mut out), 3);
        assert_eq!(out[..4], [0xff, 0b1111_1101, 0b11, 0]);
    }

    #[test]
    fn a_closed_stream_ends_with_a_one() {
        for bits in 0..=24u32 {
            let mut out = [0; 16];
            let mut sink = Sink::new(0);
            sink.add(0, bits);
            let len = sink.close(&mut out);
            assert_eq!(len, bits as usize / 8 + 1);
            assert_eq!(out[len - 1], 1 << (bits % 8));
        }
    }

    #[test]
    fn higher_bits_of_a_value_are_ignored() {
        let mut out = [0; 16];
        let mut sink = Sink::new(0);
        assert_eq!(sink.add(0b1011, 2), 0b11 << 62 | 0b10);
        // Without any bits a value only makes the register dirty.
        assert_eq!(sink.add(0b111, 0), 0b111);
        assert_eq!(sink.add(0b110, 1), 0b11);
        assert_eq!(sink.finish(&mut out), 1);
        assert_eq!(out[0], 0b011);
    }

    #[test]
    fn every_width_and_fill() {
        for width in 1..=Sink::ROOM {
            let mut out = [0; 8 * 65 + Sink::MARGIN];
            let mut expected = [0u8; 8 * 65 + Sink::MARGIN];
            let mut sink = Sink::new(0);
            let mut codes = Sink::new(0);
            let mut codes_out = out;
            let mut at = 0;
            for i in 1..=64u64 {
                let value = i.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - width);
                sink.add(value, width);
                sink.flush(&mut out);
                if width <= 56 {
                    codes.add_last_code(value << (64 - width) | u64::from(width));
                    codes.flush(&mut codes_out);
                }
                for bit in 0..width {
                    expected[at / 8] |= ((value >> bit & 1) as u8) << (at % 8);
                    at += 1;
                }
            }
            let end = at.div_ceil(8);
            assert_eq!(sink.finish(&mut out), end);
            assert_eq!(out[..end], expected[..end], "{width}");
            if width <= 56 {
                assert_eq!(codes.finish(&mut codes_out), end);
                assert_eq!(codes_out[..end], expected[..end], "{width}");
            }
        }
    }
}
