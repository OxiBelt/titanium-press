//! The bit writer: DEFLATE packs bits from the least significant end of
//! each byte (RFC 1951 section 3.1.1).

/// Accumulates bits in a 64-bit register and appends them to the output
/// four bytes at a time.
///
/// Between calls the register holds fewer than 32 bits, so one call can
/// add up to 32 bits without overflow.
#[derive(Clone, Debug, Default)]
pub(super) struct BitWriter {
    bits: u64,
    count: u32,
}

impl BitWriter {
    pub(super) const fn new() -> Self {
        Self { bits: 0, count: 0 }
    }

    /// Appends the `count` low bits of `value`, least significant first.
    ///
    /// `count` is at most 32 and `value` has no bits above `count`.
    #[inline(always)]
    pub(super) fn put(&mut self, out: &mut Vec<u8>, value: u64, count: u32) {
        debug_assert!(count <= 32 && value >> count == 0);
        self.bits |= value << self.count;
        self.count += count;
        if self.count >= 32 {
            out.extend_from_slice(&(self.bits as u32).to_le_bytes());
            self.bits >>= 32;
            self.count -= 32;
        }
    }

    /// The number of bits written into the current partial byte, 0 to 7.
    pub(super) const fn bit_offset(&self) -> u32 {
        self.count % 8
    }

    /// Pads the current partial byte with zero bits and appends every
    /// pending byte, leaving the register empty.
    pub(super) fn align(&mut self, out: &mut Vec<u8>) {
        let bytes = self.count.div_ceil(8);
        out.extend_from_slice(&self.bits.to_le_bytes()[..bytes as usize]);
        self.bits = 0;
        self.count = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_least_significant_bit_first() {
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        w.put(&mut out, 0b1, 1);
        w.put(&mut out, 0b10, 2);
        w.put(&mut out, 0b11111, 5);
        assert_eq!(w.bit_offset(), 0);
        w.put(&mut out, 0x3, 2);
        assert_eq!(w.bit_offset(), 2);
        w.align(&mut out);
        assert_eq!(out, [0b1111_1101, 0b0000_0011]);
        assert_eq!(w.bit_offset(), 0);
        w.align(&mut out);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn crosses_the_register_boundary() {
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        // 7 + 32 + 32 + 1 bits, then padding.
        w.put(&mut out, 0x55, 7);
        w.put(&mut out, 0xdead_beef, 32);
        w.put(&mut out, 0x0123_4567, 32);
        w.put(&mut out, 1, 1);
        w.align(&mut out);
        let mut expected: u128 = 0x55;
        expected |= 0xdead_beef << 7;
        expected |= 0x0123_4567 << 39;
        expected |= 1 << 71;
        assert_eq!(out, expected.to_le_bytes()[..9]);
    }

    #[test]
    fn many_small_writes() {
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        for i in 0..1000u64 {
            w.put(&mut out, i % 8, 3);
        }
        w.align(&mut out);
        assert_eq!(out.len(), 375);
        for i in 0..1000usize {
            let bit = i * 3;
            let word = u32::from(out[bit / 8])
                | u32::from(out.get(bit / 8 + 1).copied().unwrap_or(0)) << 8;
            assert_eq!((word >> (bit % 8)) & 7, (i % 8) as u32);
        }
    }
}
