//! The bit writer: DEFLATE packs bits from the least significant end of
//! each byte (RFC 1951 section 3.1.1).
//!
//! [`BitWriter`] appends a few bits at a time to the output vector, for
//! block headers. [`Sink`] writes the symbols of a block, whose size is
//! known beforehand, into space reserved once.

use alloc::vec::Vec;

/// Accumulates bits in a 64-bit register and appends them to the output
/// four bytes at a time.
///
/// Between calls the register holds fewer than 32 bits, so one call can
/// add up to 32 bits without overflow.
#[derive(Clone, Debug, Default)]
#[cfg_attr(test, derive(PartialEq))]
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

    /// Reserves space in `out` for `bits` more bits and returns a sink for
    /// them, to be given back to [`BitWriter::end`]. Until then, this
    /// writer and the length of `out` are stale.
    pub(super) fn begin<'a>(&mut self, out: &'a mut Vec<u8>, bits: u64) -> Sink<'a> {
        let start = out.len();
        let bytes = (u64::from(self.count) + bits).div_ceil(8) as usize;
        out.resize(start + bytes + Sink::MARGIN, 0);
        let mut sink = Sink {
            out: &mut out[start..],
            pos: 0,
            bits: self.bits,
            count: self.count,
        };
        sink.flush();
        sink
    }

    /// Takes back the pending bits of a sink from [`BitWriter::begin`]
    /// on `out`, and drops the reserved space that it left unused.
    pub(super) fn end(&mut self, out: &mut Vec<u8>, sink_state: SinkEnd) {
        self.bits = sink_state.bits;
        self.count = sink_state.count;
        out.truncate(out.len() - sink_state.unused);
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

/// Writes bits into reserved space ([`BitWriter::begin`]): [`Sink::add`]
/// collects bits in a 64-bit register and [`Sink::flush`] stores its
/// whole bytes, without a branch.
///
/// A flush leaves fewer than 8 bits in the register, so up to
/// [`Sink::ROOM`] bits can be added between two flushes.
#[derive(Debug)]
pub(super) struct Sink<'a> {
    /// The reserved space, zeroed.
    out: &'a mut [u8],
    /// The bytes stored so far.
    pos: usize,
    bits: u64,
    count: u32,
}

/// What [`Sink::finish`] hands back to [`BitWriter::end`].
#[derive(Clone, Copy, Debug)]
pub(super) struct SinkEnd {
    bits: u64,
    count: u32,
    /// The reserved bytes that were not used.
    unused: usize,
}

impl Sink<'_> {
    /// The bits that fit between two flushes.
    pub(super) const ROOM: u32 = 56;
    /// The bytes reserved past the last one written: a flush stores the
    /// whole register.
    const MARGIN: usize = 8;

    /// Adds the `count` low bits of `value`, least significant first.
    /// `value` has no bits above `count`, and at most [`Sink::ROOM`] bits
    /// are added between two flushes.
    #[inline(always)]
    pub(super) fn add(&mut self, value: u64, count: u32) {
        debug_assert!(self.count + count <= 63 && value >> count == 0);
        self.bits |= value << (self.count & 63);
        self.count += count;
    }

    /// Stores the whole bytes of the register. Writing more bits than
    /// were reserved panics.
    #[inline(always)]
    pub(super) fn flush(&mut self) {
        self.out[self.pos..self.pos + 8].copy_from_slice(&self.bits.to_le_bytes());
        self.pos += (self.count >> 3) as usize;
        self.bits >>= self.count & 56;
        self.count &= 7;
    }

    /// Flushes and ends the sink.
    pub(super) fn finish(mut self) -> SinkEnd {
        self.flush();
        SinkEnd {
            bits: self.bits,
            count: self.count,
            unused: self.out.len() - self.pos,
        }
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
    fn sink_continues_the_writer() {
        // Every state of the writer (0 to 31 pending bits) before a sink,
        // and every bit count in the sink.
        for pending in 0..32u32 {
            for width in 1..=Sink::ROOM {
                let mut expected = Vec::new();
                let mut plain = BitWriter::new();
                let mut out = Vec::new();
                let mut w = BitWriter::new();
                let value = |i: u64| (i + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> (64 - width);
                let first = 0x5555_5555_u64 & ((1 << pending) - 1);
                plain.put(&mut expected, first, pending);
                w.put(&mut out, first, pending);
                let mut sink = w.begin(&mut out, 20 * u64::from(width));
                for i in 0..20u64 {
                    sink.add(value(i), width);
                    sink.flush();
                    let v = value(i);
                    plain.put(&mut expected, v & 0xffff_ffff, width.min(32));
                    plain.put(&mut expected, v >> 32, width.saturating_sub(32));
                }
                let end = sink.finish();
                w.end(&mut out, end);
                assert!(w.count < 8);
                w.put(&mut out, 0x7, 3);
                plain.put(&mut expected, 0x7, 3);
                w.align(&mut out);
                plain.align(&mut expected);
                assert_eq!(out, expected, "{pending} {width}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "range end index")]
    fn sink_does_not_write_past_its_reservation() {
        let mut out = Vec::new();
        let mut w = BitWriter::new();
        let mut sink = w.begin(&mut out, 64);
        for _ in 0..4 {
            sink.add(0xffff_ffff_ffff, 48);
            sink.flush();
        }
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
